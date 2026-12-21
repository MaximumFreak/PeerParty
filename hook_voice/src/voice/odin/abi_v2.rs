//! ODIN Voice 2.x C ABI stand-in (`odin_initialize` / `odin_v2.h`, 63 exports).

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ffi::{CString, c_char, c_void};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Lan, PeerId};
use peerparty_hook_rt::util::{encoding, json};

use crate::log;
use crate::net::{self, Front};
use crate::voice::{self, RoomEvent};

use super::state::{
    MAX_DATAGRAM_LEN, MAX_MSG_LEN, MAX_RING_SAMPLES, MAX_USER_DATA, access_key_id,
    access_key_public, convert_interleaved_f32, decode_hello, decode_position, decode_v2_datagram,
    decode_v2_socket_data, decode_v2_socket_reset, encode_hello, encode_position, encode_tagged,
    encode_v2_datagram, encode_v2_socket_data, encode_v2_socket_reset, generate_access_key,
    parse_auth, parse_user_data_json, peer_id_u32, push_ring, rms_dbfs, sign_local_jwt,
    voice_room_name, wire, write_c_string,
};
use super::x64::{active, real};

const DATAGRAM_MAGIC: &[u8; 4] = b"ODN2";
const OPUS_RATE: u32 = 48_000;
const OPUS_FRAME_SAMPLES: usize = 960; // 20 ms @ 48 kHz

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code, reason = "mirrors vendor C ABI declarations")]
pub enum OdinError {
    Success = 0,
    NoData = 1,
    InitializationFailed = -1,
    UnsupportedVersion = -2,
    UnexpectedState = -3,
    Closed = -4,
    AlreadyInUse = -5,
    ArgumentNull = -11,
    ArgumentTooSmall = -12,
    ArgumentOutOfBounds = -13,
    ArgumentInvalidString = -14,
    ArgumentInvalidHandle = -15,
    ArgumentInvalidId = -16,
    ArgumentInvalidJson = -17,
    ArgumentInvalidCipher = -18,
    ArgumentTooLarge = -19,
    InvalidVersion = -21,
    InvalidAccessKey = -22,
    InvalidUri = -23,
    InvalidToken = -24,
    InvalidEffect = -25,
    InvalidMsgPack = -26,
    InvalidJson = -27,
    TokenRoomRejected = -31,
    TokenMissingCustomer = -32,
    AudioProcessingFailed = -41,
    AudioCodecCreationFailed = -42,
    AudioEncodingFailed = -43,
    AudioDecodingFailed = -44,
    AudioPositionLimitReached = -45,
    AudioVoiceIsolationFailed = -46,
}

impl crate::sys::ffi::FfiDefault for OdinError {
    fn ffi_default() -> Self {
        Self::UnexpectedState
    }
}

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code, reason = "mirrors vendor C ABI declarations")]
pub enum OdinAudioEvents {
    IsSilentChanged = 1,
    PositionsChanged = 2,
    All = -1,
}

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[allow(dead_code, reason = "mirrors vendor C ABI declarations")]
pub enum OdinNoiseSuppressionLevel {
    #[default]
    None = 0,
    Low = 1,
    Moderate = 2,
    High = 3,
    VeryHigh = 4,
}

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[allow(dead_code, reason = "mirrors vendor C ABI declarations")]
pub enum OdinGainControllerVersion {
    #[default]
    Disabled = 0,
    V1 = 1,
    V2 = 2,
}

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OdinEffectType {
    Vad = 0,
    Apm = 1,
    Vi = 2,
    Custom = 3,
}

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OdinSocketKind {
    Reliable = 0,
    Unreliable = 1,
}

/// Opaque C handle types (each allocated as a tiny unique sentinel on the heap so pointer
/// identity is guaranteed unique and non-null).
#[repr(C)]
pub struct OdinRoom {
    id: usize,
}

#[repr(C)]
pub struct OdinEncoder {
    id: usize,
}

#[repr(C)]
pub struct OdinDecoder {
    id: usize,
}

#[repr(C)]
pub struct OdinPipeline {
    id: usize,
}

#[repr(C)]
pub struct OdinSocket {
    id: usize,
}

#[repr(C)]
pub struct OdinTokenGenerator {
    access_key: String,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OdinDatagramProperties {
    pub peer_id: u32,
    pub channel_mask: u64,
    pub ssrc_id: u32,
    pub reserved: [u32; 4],
}

type OnDatagramFn =
    unsafe extern "C" fn(*mut OdinRoom, *const OdinDatagramProperties, *const u8, u32, *mut c_void);
type OnRpcFn = unsafe extern "C" fn(*mut OdinRoom, *const c_char, *mut c_void);
type OnSocketFn = unsafe extern "C" fn(*mut OdinSocket, *const u8, u32, *mut c_void);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OdinRoomEvents {
    pub on_datagram: Option<OnDatagramFn>,
    pub on_rpc: Option<OnRpcFn>,
    pub on_socket: Option<OnSocketFn>,
    pub user_data: *mut c_void,
}

type CipherInitFn = unsafe extern "C" fn(*mut OdinCipher, *mut OdinRoom) -> i32;
type CipherFreeFn = unsafe extern "C" fn(*mut OdinCipher);
type CipherOnEventFn = unsafe extern "C" fn(*mut OdinCipher, *const u8, u32);
type CipherEncryptFn = unsafe extern "C" fn(*mut OdinCipher, *const u8, u32, *mut u8, u32) -> i32;
type CipherDecryptFn =
    unsafe extern "C" fn(*mut OdinCipher, u32, *const u8, u32, *mut u8, u32) -> i32;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OdinCipher {
    pub init: Option<CipherInitFn>,
    pub free: Option<CipherFreeFn>,
    pub on_event: Option<CipherOnEventFn>,
    pub encrypt_datagram: Option<CipherEncryptFn>,
    pub decrypt_datagram: Option<CipherDecryptFn>,
    pub encrypt_message: Option<CipherEncryptFn>,
    pub decrypt_message: Option<CipherDecryptFn>,
    pub encrypt_user_data: Option<CipherEncryptFn>,
    pub decrypt_user_data: Option<CipherDecryptFn>,
    pub additional_capacity_datagram: u32,
    pub additional_capacity_message: u32,
    pub additional_capacity_user_data: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct OdinConnectionStats {
    pub udp_tx_datagrams: u64,
    pub udp_tx_bytes: u64,
    pub udp_rx_datagrams: u64,
    pub udp_rx_bytes: u64,
    pub rtt: f32,
    pub packet_loss: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct OdinDecoderStats {
    pub packets_received: u64,
    pub packets_lost: u64,
    pub jitter: f32,
    pub delay: f32,
    pub packet_loss: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct OdinPosition {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

pub type OdinDecoderEventCallback = unsafe extern "C" fn(*mut OdinDecoder, i32, *mut c_void);
pub type OdinEncoderEventCallback = unsafe extern "C" fn(*mut OdinEncoder, i32, *mut c_void);
pub type OdinCustomEffectCallback = unsafe extern "C" fn(*mut f32, u32, *mut bool, *const c_void);
pub type OdinLoggingHook = unsafe extern "C" fn(*const c_char);

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct OdinSensitivityConfig {
    pub enabled: bool,
    pub attack_threshold: f32,
    pub release_threshold: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct OdinVadConfig {
    pub voice_activity: OdinSensitivityConfig,
    pub volume_gate: OdinSensitivityConfig,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct OdinApmConfig {
    pub echo_canceller: bool,
    pub high_pass_filter: bool,
    pub transient_suppressor: bool,
    pub noise_suppression_level: OdinNoiseSuppressionLevel,
    pub gain_controller_version: OdinGainControllerVersion,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct OdinViConfig {
    pub enabled: bool,
    pub attenuation_limit_db: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct OdinSocketInfo {
    pub room: *mut OdinRoom,
    pub kind: OdinSocketKind,
    pub is_inbound: bool,
    pub remote_peer_id: u32,
    pub label: i32,
    pub priority: i32,
    pub unsent_bytes: u32,
}

thread_local! {
    static LAST_ERROR: RefCell<CString> = RefCell::new(CString::default());
}

fn set_last_error(msg: &str) {
    let clean: String = msg.chars().filter(|&c| c != '\0').collect();
    LAST_ERROR.with(|cell| {
        *cell.borrow_mut() = CString::new(clean).unwrap_or_default();
    });
}

fn clear_last_error() {
    LAST_ERROR.with(|cell| {
        *cell.borrow_mut() = CString::default();
    });
}

fn err(code: OdinError, msg: &str) -> OdinError {
    set_last_error(msg);
    code
}

// ---- Internal State ----

#[derive(Clone, Copy)]
struct RoomCallbacks {
    on_datagram: Option<OnDatagramFn>,
    on_rpc: Option<OnRpcFn>,
    on_socket: Option<OnSocketFn>,
    user_data: usize,
}

struct RemotePeerV2 {
    lan_peer: PeerId,
    odin_id: u32,
    user_id: String,
}

struct RoomV2 {
    ptr: usize,
    closed: bool,
    room_name: String,
    voice_room: String,
    connection_id: u32,
    own_peer_id: u32,
    own_user_id: String,
    own_user_data: Vec<u8>,
    room_user_data: Vec<u8>,
    own_pos: [f32; 3],
    callbacks: RoomCallbacks,
    cipher_ptr: usize,
    peers: HashMap<PeerId, RemotePeerV2>,
    stats: OdinConnectionStats,
    ssrc_id: u32,
}

#[derive(Clone)]
enum EffectKind {
    Vad(OdinVadConfig),
    Apm(OdinApmConfig),
    Vi(OdinViConfig),
    Custom {
        callback: OdinCustomEffectCallback,
        user_data: usize,
    },
}

struct EffectEntry {
    id: u32,
    kind: EffectKind,
}

struct PipelineState {
    next_effect_id: u32,
    effects: Vec<EffectEntry>,
}

impl Default for PipelineState {
    fn default() -> Self {
        Self {
            next_effect_id: 1,
            effects: Vec::new(),
        }
    }
}

struct EncoderState {
    ptr: usize,
    pipeline_ptr: usize,
    peer_id: u32,
    sample_rate: u32,
    channels: usize,
    pcm_acc: VecDeque<f32>,
    out_queue: VecDeque<Vec<u8>>,
    positions: BTreeMap<u64, OdinPosition>,
    is_silent: bool,
    event_filter: i32,
    event_cb: Option<(OdinEncoderEventCallback, usize)>,
    opus: Option<Box<rusty_opus::OpusEncoder>>,
}

struct DecoderState {
    ptr: usize,
    pipeline_ptr: usize,
    sample_rate: u32,
    channels: usize,
    pcm_out: VecDeque<f32>,
    active_channels: u64,
    positions: BTreeMap<u64, OdinPosition>,
    is_silent: bool,
    stats: OdinDecoderStats,
    event_filter: i32,
    event_cb: Option<(OdinDecoderEventCallback, usize)>,
    opus: Option<(usize, Box<rusty_opus::OpusDecoder>)>,
}

struct SocketState {
    ptr: usize,
    room_id: usize,
    room_ptr: usize,
    kind: OdinSocketKind,
    is_inbound: bool,
    remote_peer_id: u32,
    label: i32,
    priority: i32,
    send_closed: bool,
}

struct DeferredFree {
    cipher_ptr: usize,
    sockets: Vec<usize>,
    room_ptr: usize,
}

struct V2State {
    initialized: bool,
    next_id: usize,
    next_conn_id: u32,
    rooms: HashMap<usize, RoomV2>,
    encoders: HashMap<usize, EncoderState>,
    decoders: HashMap<usize, DecoderState>,
    pipelines: HashMap<usize, PipelineState>,
    sockets: HashMap<usize, SocketState>,
    inbound_sockets: HashMap<(usize, u32, i32), usize>,
    pump_stop: Option<Arc<AtomicBool>>,
    pump_thread: Option<std::thread::JoinHandle<()>>,
    deferred_frees: Vec<DeferredFree>,
    log_hook: Option<(u32, OdinLoggingHook)>,
}

impl Default for V2State {
    fn default() -> Self {
        Self {
            initialized: false,
            next_id: 1,
            next_conn_id: 1,
            rooms: HashMap::new(),
            encoders: HashMap::new(),
            decoders: HashMap::new(),
            pipelines: HashMap::new(),
            sockets: HashMap::new(),
            inbound_sockets: HashMap::new(),
            pump_stop: None,
            pump_thread: None,
            deferred_frees: Vec::new(),
            log_hook: None,
        }
    }
}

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
        if let Some(free_fn) = unsafe { (*cp).free } {
            unsafe { free_fn(cp) };
        }
    }
    for sp in sockets {
        if sp != 0 {
            drop(unsafe { Box::from_raw(sp as *mut OdinSocket) });
        }
    }
    if room_ptr != 0 {
        drop(unsafe { Box::from_raw(room_ptr as *mut OdinRoom) });
    }
}

impl V2State {
    fn alloc_id(&mut self) -> usize {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        id
    }
}

// ---- Datagram wire format for v2 encoder <-> decoder ----

fn pack_v2_audio_datagram(
    peer_id: u32,
    channel_mask: u64,
    channels: u8,
    positions: &BTreeMap<u64, OdinPosition>,
    is_opus: bool,
    payload: &[u8],
) -> Vec<u8> {
    let pos_count = positions.len().min(32);
    let mut out = Vec::with_capacity(4 + 4 + 8 + 1 + 1 + 1 + pos_count * 20 + payload.len());
    out.extend_from_slice(DATAGRAM_MAGIC);
    out.extend_from_slice(&peer_id.to_le_bytes());
    out.extend_from_slice(&channel_mask.to_le_bytes());
    out.push(channels);
    out.push(u8::from(is_opus));
    out.push(pos_count as u8);
    for (&mask, pos) in positions.iter().take(pos_count) {
        out.extend_from_slice(&mask.to_le_bytes());
        out.extend_from_slice(&pos.x.to_le_bytes());
        out.extend_from_slice(&pos.y.to_le_bytes());
        out.extend_from_slice(&pos.z.to_le_bytes());
    }
    out.extend_from_slice(payload);
    out
}

struct UnpackedV2Datagram<'a> {
    channel_mask: u64,
    channels: usize,
    is_opus: bool,
    positions: BTreeMap<u64, OdinPosition>,
    payload: &'a [u8],
}

fn unpack_v2_audio_datagram(bytes: &[u8]) -> Option<UnpackedV2Datagram<'_>> {
    if bytes.len() < 19 || &bytes[0..4] != DATAGRAM_MAGIC {
        return None;
    }
    let channel_mask = u64::from_le_bytes(bytes[8..16].try_into().ok()?);
    let channels = (bytes[16] as usize).clamp(1, 2);
    let is_opus = bytes[17] != 0;
    let pos_count = bytes[18] as usize;
    let header_end = 19usize.checked_add(pos_count.checked_mul(20)?)?;
    if bytes.len() < header_end {
        return None;
    }
    let mut positions = BTreeMap::new();
    let mut cursor = 19;
    for _ in 0..pos_count {
        let mask = u64::from_le_bytes(bytes[cursor..cursor + 8].try_into().ok()?);
        let x = f32::from_le_bytes(bytes[cursor + 8..cursor + 12].try_into().ok()?);
        let y = f32::from_le_bytes(bytes[cursor + 12..cursor + 16].try_into().ok()?);
        let z = f32::from_le_bytes(bytes[cursor + 16..cursor + 20].try_into().ok()?);
        cursor += 20;
        if x.is_finite() && y.is_finite() && z.is_finite() {
            positions.insert(mask, OdinPosition { x, y, z });
        }
    }
    Some(UnpackedV2Datagram {
        channel_mask,
        channels,
        is_opus,
        positions,
        payload: &bytes[header_end..],
    })
}

// ---- Out-of-lock callback dispatch ----

enum PendingV2Call {
    Rpc {
        room_ptr: usize,
        cb: OnRpcFn,
        user_data: usize,
        json: CString,
    },
    Datagram {
        room_ptr: usize,
        cb: OnDatagramFn,
        user_data: usize,
        props: OdinDatagramProperties,
        bytes: Vec<u8>,
        cipher_ptr: usize,
    },
    Socket {
        socket_ptr: usize,
        cb: OnSocketFn,
        user_data: usize,
        bytes: Vec<u8>,
    },
}

fn to_cstring(s: &str) -> CString {
    let clean: String = s.chars().filter(|&c| c != '\0').collect();
    CString::new(clean).unwrap_or_default()
}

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
                unsafe {
                    cb(
                        room_ptr as *mut OdinRoom,
                        json.as_ptr(),
                        user_data as *mut c_void,
                    )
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
                    if let Some(decrypt) = unsafe { (*cipher).decrypt_datagram } {
                        let mut plain = vec![0u8; bytes.len().max(1)];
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
                unsafe {
                    cb(
                        room_ptr as *mut OdinRoom,
                        &props,
                        bytes.as_ptr(),
                        bytes.len() as u32,
                        user_data as *mut c_void,
                    )
                };
            }
            PendingV2Call::Socket {
                socket_ptr,
                cb,
                user_data,
                bytes,
            } => {
                unsafe {
                    cb(
                        socket_ptr as *mut OdinSocket,
                        bytes.as_ptr(),
                        bytes.len() as u32,
                        user_data as *mut c_void,
                    )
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
            let events = voice::take(&voice_room);
            for ev in events {
                match ev {
                    RoomEvent::Joined(peer) => {
                        if let Some(r) = s.rooms.get(&rid) {
                            let msg = encode_hello(
                                r.own_peer_id,
                                &r.own_user_id,
                                &r.own_user_data,
                                Some(r.own_pos),
                            );
                            hellos.push((voice_room.clone(), peer, msg));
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
                                    json::Json::obj(vec![(
                                        "peer_id",
                                        json::Json::u64(u64::from(odin_id)),
                                    )]),
                                ),
                            });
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
                                if let Some(r) = s.rooms.get_mut(&rid)
                                    && !r.peers.contains_key(&peer)
                                {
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
                                                    (
                                                        "peer_id",
                                                        json::Json::u64(u64::from(hello.peer_id)),
                                                    ),
                                                    ("user_id", json::Json::str(hello.user_id)),
                                                    ("user_data", json::Json::str(ud_b64)),
                                                ]),
                                            ),
                                        });
                                    }
                                }
                            }
                            wire::PEER_USER_DATA => {
                                let payload: Vec<u8> =
                                    bytes[1..].iter().copied().take(MAX_USER_DATA).collect();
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
                                                    (
                                                        "peer_id",
                                                        json::Json::u64(u64::from(odin_id)),
                                                    ),
                                                    (
                                                        "user_data",
                                                        json::Json::str(encoding::base64(&payload)),
                                                    ),
                                                ]),
                                            ),
                                        });
                                    }
                                }
                            }
                            wire::ROOM_USER_DATA => {
                                let payload: Vec<u8> =
                                    bytes[1..].iter().copied().take(MAX_USER_DATA).collect();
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
                                let _ = decode_position(&bytes);
                            }
                            wire::MESSAGE => {
                                let payload: Vec<u8> =
                                    bytes[1..].iter().copied().take(MAX_MSG_LEN).collect();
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
                                                    (
                                                        "sender_peer_id",
                                                        json::Json::u64(u64::from(odin_id)),
                                                    ),
                                                    (
                                                        "message",
                                                        json::Json::str(encoding::base64(&payload)),
                                                    ),
                                                ]),
                                            ),
                                        });
                                    }
                                }
                            }
                            wire::V2_DATAGRAM => {
                                if let Some((channel_mask, ssrc_id, payload)) =
                                    decode_v2_datagram(&bytes)
                                    && let Some(r) = s.rooms.get_mut(&rid)
                                {
                                    r.stats.udp_rx_datagrams =
                                        r.stats.udp_rx_datagrams.saturating_add(1);
                                    r.stats.udp_rx_bytes =
                                        r.stats.udp_rx_bytes.saturating_add(payload.len() as u64);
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
                            wire::V2_SOCKET_DATA => {
                                if let Some((kind_byte, label, priority, payload)) =
                                    decode_v2_socket_data(&bytes)
                                {
                                    let room_meta = s.rooms.get(&rid).map(|r| {
                                        let odin_id = r
                                            .peers
                                            .get(&peer)
                                            .map_or_else(|| peer_id_u32(peer), |rp| rp.odin_id);
                                        (r.ptr, odin_id, r.callbacks)
                                    });
                                    if let Some((room_ptr, odin_id, cbs)) = room_meta
                                        && let Some(on_socket) = cbs.on_socket
                                    {
                                        let key = (rid, odin_id, label);
                                        let sock_ptr = if let Some(&existing_id) =
                                            s.inbound_sockets.get(&key)
                                            && let Some(sk) = s.sockets.get(&existing_id)
                                        {
                                            sk.ptr
                                        } else {
                                            let sid = s.alloc_id();
                                            let raw_sock =
                                                Box::into_raw(Box::new(OdinSocket { id: sid }))
                                                    as usize;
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
                                }
                            }
                            wire::V2_SOCKET_RESET => {
                                if let Some(label) = decode_v2_socket_reset(&bytes) {
                                    let odin_id = s.rooms.get(&rid).map(|r| {
                                        r.peers
                                            .get(&peer)
                                            .map_or_else(|| peer_id_u32(peer), |rp| rp.odin_id)
                                    });
                                    if let Some(odin_id) = odin_id
                                        && let Some(&sid) =
                                            s.inbound_sockets.get(&(rid, odin_id, label))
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
                    RoomEvent::Audio(_, _) | RoomEvent::Speaking(_, _) => {}
                }
            }
        }
    }

    for (voice_room, peer, msg) in hellos {
        voice::send_data_to(lan, &voice_room, &[peer], &msg);
    }
    dispatch_calls(calls);
}

unsafe fn read_cstr(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    crate::sys::read::utf8(ptr as usize, MAX_USER_DATA)
}

fn write_u32_c_string(text: &str, out: *mut c_char, out_len: *mut u32) -> OdinError {
    if out_len.is_null() {
        return err(OdinError::ArgumentNull, "length pointer is null");
    }
    let cap = unsafe { *out_len } as usize;
    match write_c_string(text, out as *mut u8, cap) {
        Ok(written) => {
            unsafe { out_len.write(written as u32) };
            OdinError::Success
        }
        Err(required) => {
            unsafe { out_len.write(required as u32) };
            err(OdinError::ArgumentTooSmall, "output buffer too small")
        }
    }
}

macro_rules! fwd {
    ($name:ident, $ty:ty, $($arg:expr),*) => {{
        let f = real(stringify!($name));
        if f != 0 {
            return unsafe { std::mem::transmute::<usize, $ty>(f)($($arg),*) };
        }
    }};
}

// ---- Runtime & Errors (4 exports) ----

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_initialize(version: *const c_char) -> OdinError {
        if !active() {
            fwd!(odin_initialize, unsafe extern "C" fn(*const c_char) -> OdinError, version);
            return OdinError::InitializationFailed;
        }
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

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_shutdown() {
        if !active() {
            fwd!(odin_shutdown, unsafe extern "C" fn(), );
            return;
        }
        let rooms_to_leave: Vec<String>;
        let ciphers_to_free: Vec<usize>;
        let sockets_to_free: Vec<usize>;
        let deferred: Vec<DeferredFree>;
        let pump_thread: Option<std::thread::JoinHandle<()>>;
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
            ciphers_to_free = s
                .rooms
                .values()
                .filter_map(|r| (r.cipher_ptr != 0).then_some(r.cipher_ptr))
                .collect();
            sockets_to_free = s.sockets.values().map(|sk| sk.ptr).collect();
            deferred = std::mem::take(&mut s.deferred_frees);
            s.rooms.clear();
            s.sockets.clear();
            s.inbound_sockets.clear();
        }
        if let Some(handle) = pump_thread
            && handle.thread().id() != std::thread::current().id()
        {
            let _ = handle.join();
        }
        if !IN_DISPATCH.get() {
            let _drain = crate::voice::lock_sdk(&DISPATCH_LOCK, "voice.odin.v2.dispatch");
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
        for item in deferred {
            free_v2_resources(item.cipher_ptr, item.sockets, item.room_ptr);
        }
        log!("odin(v2): runtime shut down");
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_error_get_last_error() -> *const c_char {
        if !active() {
            fwd!(odin_error_get_last_error, unsafe extern "C" fn() -> *const c_char, );
            return c"".as_ptr();
        }
        LAST_ERROR.with(|cell| cell.borrow().as_ptr())
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_error_reset_last_error() {
        if !active() {
            fwd!(odin_error_reset_last_error, unsafe extern "C" fn(), );
            return;
        }
        clear_last_error();
    }
}

// ---- Room (10 exports) ----

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_room_create(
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
        if out_room.is_null() || authentication.is_null() {
            return err(OdinError::ArgumentNull, "authentication or out_room is null");
        }
        let _gw = unsafe { read_cstr(gateway) };
        let Some(auth_str) = (unsafe { read_cstr(authentication) }) else {
            return err(OdinError::ArgumentInvalidString, "invalid authentication UTF-8");
        };
        let fallback_user = net::lan()
            .map_or_else(|| "player".to_string(), |l| format!("peer-{}", peer_id_u32(l.me())));
        let parsed = parse_auth(&auth_str, &fallback_user);
        let vr = voice_room_name(&parsed.room_id);
        let own_peer_id = net::lan().map_or(1, |l| peer_id_u32(l.me()));

        let callbacks = if events.is_null() {
            RoomCallbacks {
                on_datagram: None,
                on_rpc: None,
                on_socket: None,
                user_data: 0,
            }
        } else {
            let e = unsafe { &*events };
            RoomCallbacks {
                on_datagram: e.on_datagram,
                on_rpc: e.on_rpc,
                on_socket: e.on_socket,
                user_data: e.user_data as usize,
            }
        };

        let (room_ptr, hello_msg, initial_calls) = {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
            if !s.initialized {
                return err(OdinError::UnexpectedState, "ODIN runtime not initialized");
            }
            let id = s.alloc_id();
            let conn_id = s.next_conn_id;
            s.next_conn_id = s.next_conn_id.wrapping_add(1).max(1);
            let raw_room = Box::into_raw(Box::new(OdinRoom { id }));
            let ptr = raw_room as usize;
            let ud = parsed.initial_user_data.unwrap_or_default();
            let pos = parsed.initial_position.unwrap_or([0.0, 0.0, 0.0]);
            let hello = encode_hello(own_peer_id, &parsed.user_id, &ud, parsed.initial_position);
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
            (raw_room, hello, evs)
        };

        if !cipher.is_null()
            && let Some(init_fn) = unsafe { (*cipher).init }
        {
            let _ = unsafe { init_fn(cipher, room_ptr) };
        }
        unsafe { out_room.write(room_ptr) };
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
    unsafe extern "C" fn odin_room_close(room: *mut OdinRoom) {
        if !active() {
            fwd!(odin_room_close, unsafe extern "C" fn(*mut OdinRoom), room);
            return;
        }
        if room.is_null() {
            return;
        }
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
    unsafe extern "C" fn odin_room_get_name(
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
    unsafe extern "C" fn odin_room_get_connection_id(room: *mut OdinRoom) -> u32 {
        if !active() {
            fwd!(odin_room_get_connection_id, unsafe extern "C" fn(*mut OdinRoom) -> u32, room);
            return 0;
        }
        if room.is_null() {
            return 0;
        }
        let id = unsafe { (*room).id };
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        s.rooms.get(&id).filter(|r| !r.closed).map_or(0, |r| r.connection_id)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_room_get_connection_stats(
        room: *mut OdinRoom,
        out_stats: *mut OdinConnectionStats,
    ) -> OdinError {
        if !active() {
            fwd!(odin_room_get_connection_stats, unsafe extern "C" fn(*mut OdinRoom, *mut OdinConnectionStats) -> OdinError, room, out_stats);
            return OdinError::InitializationFailed;
        }
        if room.is_null() || out_stats.is_null() {
            return err(OdinError::ArgumentNull, "room or out_stats is null");
        }
        let id = unsafe { (*room).id };
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(r) = s.rooms.get(&id) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid room handle");
        };
        unsafe { out_stats.write(r.stats) };
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_room_resend_user_data(room: *mut OdinRoom) -> OdinError {
        if !active() {
            fwd!(odin_room_resend_user_data, unsafe extern "C" fn(*mut OdinRoom) -> OdinError, room);
            return OdinError::InitializationFailed;
        }
        if room.is_null() {
            return err(OdinError::ArgumentNull, "room is null");
        }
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
    unsafe extern "C" fn odin_room_send_rpc(room: *mut OdinRoom, json_ptr: *const c_char) -> OdinError {
        if !active() {
            fwd!(odin_room_send_rpc, unsafe extern "C" fn(*mut OdinRoom, *const c_char) -> OdinError, room, json_ptr);
            return OdinError::InitializationFailed;
        }
        if room.is_null() || json_ptr.is_null() {
            return err(OdinError::ArgumentNull, "room or json is null");
        }
        let Some(raw) = (unsafe { read_cstr(json_ptr) }) else {
            return err(OdinError::ArgumentInvalidString, "invalid UTF-8 in RPC json");
        };
        let Some(val) = json::Json::parse(&raw) else {
            return err(OdinError::ArgumentInvalidJson, "invalid RPC JSON");
        };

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
                        r.own_user_data = ud.clone();
                        lan_broadcast = Some((
                            r.voice_room.clone(),
                            None,
                            encode_tagged(wire::PEER_USER_DATA, &ud, MAX_USER_DATA),
                        ));
                    }
                }
                "UpdateRoomUserData" => {
                    if let Some(ud) = parse_user_data_json(params.get("user_data")) {
                        r.room_user_data = ud.clone();
                        lan_broadcast = Some((
                            r.voice_room.clone(),
                            None,
                            encode_tagged(wire::ROOM_USER_DATA, &ud, MAX_USER_DATA),
                        ));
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
    unsafe extern "C" fn odin_room_send_loopback_rpc(room: *mut OdinRoom, json_ptr: *const c_char) -> OdinError {
        if !active() {
            fwd!(odin_room_send_loopback_rpc, unsafe extern "C" fn(*mut OdinRoom, *const c_char) -> OdinError, room, json_ptr);
            return OdinError::InitializationFailed;
        }
        if room.is_null() || json_ptr.is_null() {
            return err(OdinError::ArgumentNull, "room or json is null");
        }
        let Some(raw) = (unsafe { read_cstr(json_ptr) }) else {
            return err(OdinError::ArgumentInvalidString, "invalid UTF-8");
        };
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
    unsafe extern "C" fn odin_room_send_datagram(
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
        let raw_payload = if len == 0 {
            Vec::new()
        } else {
            unsafe { std::slice::from_raw_parts(bytes, len) }.to_vec()
        };
        let channel_mask = unpack_v2_audio_datagram(&raw_payload).map_or(1, |d| d.channel_mask);

        let id = unsafe { (*room).id };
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
            (r.voice_room.clone(), r.ssrc_id, r.cipher_ptr)
        };

        let wire_payload = if cipher_ptr != 0 {
            let cp = cipher_ptr as *mut OdinCipher;
            if let Some(enc) = unsafe { (*cp).encrypt_datagram } {
                let extra = unsafe { (*cp).additional_capacity_datagram } as usize;
                let max_cap = MAX_DATAGRAM_LEN.saturating_add(4096);
                let Some(cap) = raw_payload.len().checked_add(extra) else {
                    return err(OdinError::ArgumentInvalidCipher, "cipher capacity overflow");
                };
                if cap > max_cap || u32::try_from(cap).is_err() {
                    return err(
                        OdinError::ArgumentInvalidCipher,
                        "cipher additional capacity exceeds limit",
                    );
                }
                let mut out = vec![0u8; cap.max(1)];
                let n = unsafe {
                    enc(
                        cp,
                        raw_payload.as_ptr(),
                        raw_payload.len() as u32,
                        out.as_mut_ptr(),
                        out.len() as u32,
                    )
                };
                if n < 0 || (n as usize) > out.len() {
                    return err(OdinError::ArgumentInvalidCipher, "cipher encryption failed");
                }
                out.truncate(n as usize);
                out
            } else {
                raw_payload
            }
        } else {
            raw_payload
        };

        if let Some(lan) = net::lan() {
            let pkt = encode_v2_datagram(channel_mask, ssrc_id, &wire_payload);
            voice::send_data(lan, &vr, &pkt);
        }
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_room_free(room: *mut OdinRoom) {
        if !active() {
            fwd!(odin_room_free, unsafe extern "C" fn(*mut OdinRoom), room);
            return;
        }
        if room.is_null() {
            return;
        }
        unsafe { odin_room_close(room) };
        let id = unsafe { (*room).id };
        let (cipher_ptr, sockets_to_free, deferred) = {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
            let cp = s.rooms.remove(&id).map_or(0, |r| r.cipher_ptr);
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
            let _drain = crate::voice::lock_sdk(&DISPATCH_LOCK, "voice.odin.v2.dispatch");
            drop(_drain);
            free_v2_resources(cipher_ptr, sockets_to_free, room as usize);
        }
    }
}

// ---- Decoder (10 exports) ----

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_decoder_create(
        sample_rate: u32,
        stereo: bool,
        out_decoder: *mut *mut OdinDecoder,
    ) -> OdinError {
        if !active() {
            fwd!(odin_decoder_create, unsafe extern "C" fn(u32, bool, *mut *mut OdinDecoder) -> OdinError, sample_rate, stereo, out_decoder);
            return OdinError::InitializationFailed;
        }
        if out_decoder.is_null() {
            return err(OdinError::ArgumentNull, "out_decoder is null");
        }
        if !(8_000..=192_000).contains(&sample_rate) {
            return err(OdinError::ArgumentOutOfBounds, "sample_rate out of bounds");
        }
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let id = s.alloc_id();
        let pipe_id = s.alloc_id();
        let raw_dec = Box::into_raw(Box::new(OdinDecoder { id }));
        let raw_pipe = Box::into_raw(Box::new(OdinPipeline { id: pipe_id }));
        s.pipelines.insert(pipe_id, PipelineState::default());
        s.decoders.insert(
            id,
            DecoderState {
                ptr: raw_dec as usize,
                pipeline_ptr: raw_pipe as usize,
                sample_rate,
                channels: if stereo { 2 } else { 1 },
                pcm_out: VecDeque::new(),
                active_channels: 0,
                positions: BTreeMap::new(),
                is_silent: true,
                stats: OdinDecoderStats::default(),
                event_filter: 0,
                event_cb: None,
                opus: None,
            },
        );
        unsafe { out_decoder.write(raw_dec) };
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_decoder_get_pipeline(decoder: *mut OdinDecoder) -> *const OdinPipeline {
        if !active() {
            fwd!(odin_decoder_get_pipeline, unsafe extern "C" fn(*mut OdinDecoder) -> *const OdinPipeline, decoder);
            return std::ptr::null();
        }
        if decoder.is_null() {
            return std::ptr::null();
        }
        let id = unsafe { (*decoder).id };
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        s.decoders
            .get(&id)
            .map_or(std::ptr::null(), |d| d.pipeline_ptr as *const OdinPipeline)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_decoder_push(
        decoder: *mut OdinDecoder,
        datagram: *const u8,
        datagram_length: u32,
    ) -> OdinError {
        if !active() {
            fwd!(odin_decoder_push, unsafe extern "C" fn(*mut OdinDecoder, *const u8, u32) -> OdinError, decoder, datagram, datagram_length);
            return OdinError::InitializationFailed;
        }
        if decoder.is_null() || (datagram_length > 0 && datagram.is_null()) {
            return err(OdinError::ArgumentNull, "decoder or datagram is null");
        }
        if datagram_length as usize > MAX_DATAGRAM_LEN {
            return err(OdinError::ArgumentTooLarge, "datagram too large");
        }
        let bytes = if datagram_length == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(datagram, datagram_length as usize) }
        };
        let Some(unpacked) = unpack_v2_audio_datagram(bytes) else {
            return err(OdinError::AudioDecodingFailed, "unrecognized datagram format");
        };

        let id = unsafe { (*decoder).id };
        let mut notify: Option<(OdinDecoderEventCallback, usize, i32, usize)> = None;
        let mut custom_effects: Vec<(OdinCustomEffectCallback, usize)> = Vec::new();
        let mut decoded_pcm: Vec<f32>;

        {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
            let Some(dec) = s.decoders.get_mut(&id) else {
                return err(OdinError::ArgumentInvalidHandle, "invalid decoder handle");
            };
            dec.stats.packets_received = dec.stats.packets_received.saturating_add(1);
            dec.active_channels = unpacked.channel_mask;

            let pos_changed = dec.positions != unpacked.positions;
            if pos_changed {
                dec.positions = unpacked.positions;
            }

            let src_ch = unpacked.channels;
            let raw_f32 = if unpacked.is_opus {
                if dec.opus.as_ref().is_none_or(|(c, _)| *c != src_ch) {
                    let Ok(d) = rusty_opus::OpusDecoder::new(OPUS_RATE as i32, src_ch) else {
                        return err(OdinError::AudioCodecCreationFailed, "opus decoder init failed");
                    };
                    dec.opus = Some((src_ch, Box::new(d)));
                }
                let mut pcm = vec![0.0f32; OPUS_FRAME_SAMPLES * src_ch];
                let ok = if let Some((_, d)) = dec.opus.as_mut() {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        d.decode(unpacked.payload, OPUS_FRAME_SAMPLES, &mut pcm)
                    }))
                    .ok()
                    .and_then(Result::ok)
                    .is_some()
                } else {
                    false
                };
                if !ok {
                    return err(OdinError::AudioDecodingFailed, "opus decode failed");
                }
                pcm
            } else {
                unpacked
                    .payload
                    .as_chunks::<2>().0.iter()
                    .map(|c| f32::from(i16::from_le_bytes([c[0], c[1]])) / 32768.0)
                    .collect()
            };

            decoded_pcm = convert_interleaved_f32(
                &raw_f32,
                OPUS_RATE,
                src_ch,
                dec.sample_rate,
                dec.channels,
            );

            let pipe_id = unsafe { (*(dec.pipeline_ptr as *const OdinPipeline)).id };
            if pos_changed
                && let Some((cb, ud)) = dec.event_cb
                && (dec.event_filter & (OdinAudioEvents::PositionsChanged as i32)) != 0
            {
                notify = Some((cb, dec.ptr, OdinAudioEvents::PositionsChanged as i32, ud));
            }
            if let Some(pipe) = s.pipelines.get(&pipe_id) {
                for eff in &pipe.effects {
                    if let EffectKind::Custom {
                        callback,
                        user_data,
                    } = eff.kind
                    {
                        custom_effects.push((callback, user_data));
                    }
                }
            }
        }

        let mut silent = rms_dbfs(&decoded_pcm) <= -65.0;
        for (cb, ud) in custom_effects {
            unsafe {
                cb(
                    decoded_pcm.as_mut_ptr(),
                    decoded_pcm.len() as u32,
                    &mut silent,
                    ud as *const c_void,
                );
            }
        }

        let mut silent_notify: Option<(OdinDecoderEventCallback, usize, i32, usize)> = None;
        {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
            if let Some(dec) = s.decoders.get_mut(&id) {
                push_ring(&mut dec.pcm_out, &decoded_pcm, MAX_RING_SAMPLES);
                if dec.is_silent != silent {
                    dec.is_silent = silent;
                    if let Some((cb, ud)) = dec.event_cb
                        && (dec.event_filter & (OdinAudioEvents::IsSilentChanged as i32)) != 0
                    {
                        silent_notify =
                            Some((cb, dec.ptr, OdinAudioEvents::IsSilentChanged as i32, ud));
                    }
                }
            }
        }

        if let Some((cb, ptr, mask, ud)) = notify {
            unsafe { cb(ptr as *mut OdinDecoder, mask, ud as *mut c_void) };
        }
        if let Some((cb, ptr, mask, ud)) = silent_notify {
            unsafe { cb(ptr as *mut OdinDecoder, mask, ud as *mut c_void) };
        }
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_decoder_pop(
        decoder: *mut OdinDecoder,
        out_samples: *mut f32,
        out_samples_count: u32,
        out_is_silent: *mut bool,
    ) -> OdinError {
        if !active() {
            fwd!(odin_decoder_pop, unsafe extern "C" fn(*mut OdinDecoder, *mut f32, u32, *mut bool) -> OdinError, decoder, out_samples, out_samples_count, out_is_silent);
            return OdinError::InitializationFailed;
        }
        if decoder.is_null() || (out_samples_count > 0 && out_samples.is_null()) {
            return err(OdinError::ArgumentNull, "decoder or out_samples is null");
        }
        let count = out_samples_count as usize;
        if count > MAX_RING_SAMPLES {
            return err(OdinError::ArgumentTooLarge, "out_samples_count too large");
        }
        if count > 0 {
            let Some(out_bytes) = count.checked_mul(size_of::<f32>()) else {
                return err(OdinError::ArgumentTooLarge, "out_samples_count overflow");
            };
            if !crate::sys::win::writable(out_samples as usize, out_bytes) {
                return err(OdinError::ArgumentOutOfBounds, "out_samples unwritable");
            }
        }
        let id = unsafe { (*decoder).id };
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(dec) = s.decoders.get_mut(&id) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid decoder handle");
        };
        let Some(out) =
            (unsafe { crate::sys::ffi::bounded_slice_mut(out_samples, count, MAX_RING_SAMPLES) })
        else {
            return err(OdinError::ArgumentOutOfBounds, "invalid out_samples slice");
        };
        let avail = dec.pcm_out.len().min(count);
        for slot in &mut out[..avail] {
            *slot = dec.pcm_out.pop_front().unwrap_or(0.0);
        }
        for slot in &mut out[avail..] {
            *slot = 0.0;
        }
        let silent = avail == 0 || dec.is_silent;
        if !out_is_silent.is_null() {
            unsafe { out_is_silent.write(silent) };
        }
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_decoder_get_stats(
        decoder: *mut OdinDecoder,
        out_stats: *mut OdinDecoderStats,
    ) -> OdinError {
        if !active() {
            fwd!(odin_decoder_get_stats, unsafe extern "C" fn(*mut OdinDecoder, *mut OdinDecoderStats) -> OdinError, decoder, out_stats);
            return OdinError::InitializationFailed;
        }
        if decoder.is_null() || out_stats.is_null() {
            return err(OdinError::ArgumentNull, "decoder or out_stats is null");
        }
        let id = unsafe { (*decoder).id };
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(dec) = s.decoders.get(&id) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid decoder handle");
        };
        unsafe { out_stats.write(dec.stats) };
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_decoder_get_active_channels(decoder: *mut OdinDecoder) -> u64 {
        if !active() {
            fwd!(odin_decoder_get_active_channels, unsafe extern "C" fn(*mut OdinDecoder) -> u64, decoder);
            return 0;
        }
        if decoder.is_null() {
            return 0;
        }
        let id = unsafe { (*decoder).id };
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        s.decoders.get(&id).map_or(0, |d| d.active_channels)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_decoder_get_positions(
        decoder: *mut OdinDecoder,
        channel_mask: u64,
        out_positions: *mut OdinPosition,
        out_positions_length: *mut u32,
    ) -> OdinError {
        if !active() {
            fwd!(odin_decoder_get_positions, unsafe extern "C" fn(*mut OdinDecoder, u64, *mut OdinPosition, *mut u32) -> OdinError, decoder, channel_mask, out_positions, out_positions_length);
            return OdinError::InitializationFailed;
        }
        if decoder.is_null() || out_positions_length.is_null() {
            return err(OdinError::ArgumentNull, "decoder or out_positions_length is null");
        }
        let id = unsafe { (*decoder).id };
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(dec) = s.decoders.get(&id) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid decoder handle");
        };
        let matched: Vec<OdinPosition> = dec
            .positions
            .iter()
            .filter_map(|(&mask, &pos)| ((mask & channel_mask) != 0).then_some(pos))
            .collect();
        let cap = unsafe { *out_positions_length } as usize;
        if out_positions.is_null() || cap < matched.len() {
            unsafe { out_positions_length.write(matched.len() as u32) };
            return err(OdinError::ArgumentTooSmall, "positions buffer too small");
        }
        unsafe {
            std::ptr::copy_nonoverlapping(matched.as_ptr(), out_positions, matched.len());
            out_positions_length.write(matched.len() as u32);
        }
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_decoder_is_silent(decoder: *mut OdinDecoder) -> bool {
        if !active() {
            fwd!(odin_decoder_is_silent, unsafe extern "C" fn(*mut OdinDecoder) -> bool, decoder);
            return true;
        }
        if decoder.is_null() {
            return true;
        }
        let id = unsafe { (*decoder).id };
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        s.decoders.get(&id).is_none_or(|d| d.is_silent)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_decoder_set_event_callback(
        decoder: *mut OdinDecoder,
        filter: i32,
        callback: Option<OdinDecoderEventCallback>,
        user_data: *mut c_void,
    ) -> OdinError {
        if !active() {
            fwd!(odin_decoder_set_event_callback, unsafe extern "C" fn(*mut OdinDecoder, i32, Option<OdinDecoderEventCallback>, *mut c_void) -> OdinError, decoder, filter, callback, user_data);
            return OdinError::InitializationFailed;
        }
        if decoder.is_null() {
            return err(OdinError::ArgumentNull, "decoder is null");
        }
        let id = unsafe { (*decoder).id };
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(dec) = s.decoders.get_mut(&id) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid decoder handle");
        };
        dec.event_filter = filter;
        dec.event_cb = callback.map(|cb| (cb, user_data as usize));
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_decoder_free(decoder: *mut OdinDecoder) {
        if !active() {
            fwd!(odin_decoder_free, unsafe extern "C" fn(*mut OdinDecoder), decoder);
            return;
        }
        if decoder.is_null() {
            return;
        }
        let id = unsafe { (*decoder).id };
        let pipe_ptr = {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
            s.decoders.remove(&id).map(|d| {
                let pipe_id = unsafe { (*(d.pipeline_ptr as *const OdinPipeline)).id };
                s.pipelines.remove(&pipe_id);
                d.pipeline_ptr
            })
        };
        if let Some(pp) = pipe_ptr {
            drop(unsafe { Box::from_raw(pp as *mut OdinPipeline) });
        }
        drop(unsafe { Box::from_raw(decoder) });
    }
}

// ---- Encoder (10 exports) ----

fn create_encoder_impl(
    peer_id: u32,
    sample_rate: u32,
    stereo: bool,
    application_voip: bool,
    bitrate_kbps: u32,
    out_encoder: *mut *mut OdinEncoder,
) -> OdinError {
    if out_encoder.is_null() {
        return err(OdinError::ArgumentNull, "out_encoder is null");
    }
    if !(8_000..=192_000).contains(&sample_rate) {
        return err(OdinError::ArgumentOutOfBounds, "sample_rate out of bounds");
    }
    let channels = if stereo { 2 } else { 1 };
    let app = if application_voip {
        rusty_opus::Application::Voip
    } else {
        rusty_opus::Application::Audio
    };
    let opus = rusty_opus::OpusEncoder::new(OPUS_RATE as i32, channels, app)
        .ok()
        .map(|mut e| {
            e.bitrate_bps = (bitrate_kbps.clamp(8, 256) * 1000) as i32;
            Box::new(e)
        });

    let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
    let id = s.alloc_id();
    let pipe_id = s.alloc_id();
    let raw_enc = Box::into_raw(Box::new(OdinEncoder { id }));
    let raw_pipe = Box::into_raw(Box::new(OdinPipeline { id: pipe_id }));
    s.pipelines.insert(pipe_id, PipelineState::default());
    s.encoders.insert(
        id,
        EncoderState {
            ptr: raw_enc as usize,
            pipeline_ptr: raw_pipe as usize,
            peer_id,
            sample_rate,
            channels,
            pcm_acc: VecDeque::new(),
            out_queue: VecDeque::new(),
            positions: BTreeMap::new(),
            is_silent: true,
            event_filter: 0,
            event_cb: None,
            opus,
        },
    );
    unsafe { out_encoder.write(raw_enc) };
    OdinError::Success
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_encoder_create(
        peer_id: u32,
        sample_rate: u32,
        stereo: bool,
        out_encoder: *mut *mut OdinEncoder,
    ) -> OdinError {
        if !active() {
            fwd!(odin_encoder_create, unsafe extern "C" fn(u32, u32, bool, *mut *mut OdinEncoder) -> OdinError, peer_id, sample_rate, stereo, out_encoder);
            return OdinError::InitializationFailed;
        }
        create_encoder_impl(peer_id, sample_rate, stereo, true, 32, out_encoder)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_encoder_create_ex(
        peer_id: u32,
        sample_rate: u32,
        stereo: bool,
        application_voip: bool,
        bitrate_kbps: u32,
        packet_loss_perc: u32,
        update_position_interval_ms: u64,
        out_encoder: *mut *mut OdinEncoder,
    ) -> OdinError {
        if !active() {
            fwd!(
                odin_encoder_create_ex,
                unsafe extern "C" fn(u32, u32, bool, bool, u32, u32, u64, *mut *mut OdinEncoder) -> OdinError,
                peer_id,
                sample_rate,
                stereo,
                application_voip,
                bitrate_kbps,
                packet_loss_perc,
                update_position_interval_ms,
                out_encoder
            );
            return OdinError::InitializationFailed;
        }
        let _ = (packet_loss_perc, update_position_interval_ms);
        create_encoder_impl(peer_id, sample_rate, stereo, application_voip, bitrate_kbps, out_encoder)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_encoder_get_pipeline(encoder: *mut OdinEncoder) -> *const OdinPipeline {
        if !active() {
            fwd!(odin_encoder_get_pipeline, unsafe extern "C" fn(*mut OdinEncoder) -> *const OdinPipeline, encoder);
            return std::ptr::null();
        }
        if encoder.is_null() {
            return std::ptr::null();
        }
        let id = unsafe { (*encoder).id };
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        s.encoders
            .get(&id)
            .map_or(std::ptr::null(), |e| e.pipeline_ptr as *const OdinPipeline)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_encoder_push(
        encoder: *mut OdinEncoder,
        samples: *const f32,
        samples_count: u32,
    ) -> OdinError {
        if !active() {
            fwd!(odin_encoder_push, unsafe extern "C" fn(*mut OdinEncoder, *const f32, u32) -> OdinError, encoder, samples, samples_count);
            return OdinError::InitializationFailed;
        }
        if encoder.is_null() || (samples_count > 0 && samples.is_null()) {
            return err(OdinError::ArgumentNull, "encoder or samples is null");
        }
        if samples_count == 0 {
            return OdinError::Success;
        }
        if samples_count as usize > MAX_RING_SAMPLES {
            return err(OdinError::ArgumentTooLarge, "samples_count too large");
        }
        let mut work = unsafe { std::slice::from_raw_parts(samples, samples_count as usize) }.to_vec();
        let id = unsafe { (*encoder).id };

        let (custom_effects, src_rate, src_ch) = {
            let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
            let Some(enc) = s.encoders.get(&id) else {
                return err(OdinError::ArgumentInvalidHandle, "invalid encoder handle");
            };
            let pipe_id = unsafe { (*(enc.pipeline_ptr as *const OdinPipeline)).id };
            let mut effs = Vec::new();
            if let Some(pipe) = s.pipelines.get(&pipe_id) {
                for eff in &pipe.effects {
                    if let EffectKind::Custom {
                        callback,
                        user_data,
                    } = eff.kind
                    {
                        effs.push((callback, user_data));
                    }
                }
            }
            (effs, enc.sample_rate, enc.channels)
        };

        let mut silent = rms_dbfs(&work) <= -65.0;
        for (cb, ud) in custom_effects {
            unsafe {
                cb(
                    work.as_mut_ptr(),
                    work.len() as u32,
                    &mut silent,
                    ud as *const c_void,
                );
            }
        }

        let resampled = convert_interleaved_f32(&work, src_rate, src_ch, OPUS_RATE, src_ch);
        let mut notify: Option<(OdinEncoderEventCallback, usize, i32, usize)> = None;

        {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
            let Some(enc) = s.encoders.get_mut(&id) else {
                return err(OdinError::ArgumentInvalidHandle, "invalid encoder handle");
            };
            if enc.is_silent != silent {
                enc.is_silent = silent;
                if let Some((cb, ud)) = enc.event_cb
                    && (enc.event_filter & (OdinAudioEvents::IsSilentChanged as i32)) != 0
                {
                    notify = Some((cb, enc.ptr, OdinAudioEvents::IsSilentChanged as i32, ud));
                }
            }
            push_ring(&mut enc.pcm_acc, &resampled, MAX_RING_SAMPLES);
            let frame_len = OPUS_FRAME_SAMPLES * enc.channels;
            let channel_mask: u64 = if enc.positions.is_empty() {
                1
            } else {
                enc.positions.keys().fold(0u64, |acc, &m| acc | m).max(1)
            };
            while enc.pcm_acc.len() >= frame_len {
                let mut frame = Vec::with_capacity(frame_len);
                for _ in 0..frame_len {
                    frame.push(enc.pcm_acc.pop_front().unwrap_or(0.0));
                }
                let mut opus_buf = vec![0u8; 4000];
                let encoded = enc
                    .opus
                    .as_mut()
                    .and_then(|o| o.encode(&frame, OPUS_FRAME_SAMPLES, &mut opus_buf).ok());
                let datagram = if let Some(n) = encoded {
                    pack_v2_audio_datagram(
                        enc.peer_id,
                        channel_mask,
                        enc.channels as u8,
                        &enc.positions,
                        true,
                        &opus_buf[..n],
                    )
                } else {
                    let mut pcm_bytes = Vec::with_capacity(frame.len() * 2);
                    for sample in &frame {
                        let v = (sample.clamp(-1.0, 1.0) * 32767.0).round() as i16;
                        pcm_bytes.extend_from_slice(&v.to_le_bytes());
                    }
                    pack_v2_audio_datagram(
                        enc.peer_id,
                        channel_mask,
                        enc.channels as u8,
                        &enc.positions,
                        false,
                        &pcm_bytes,
                    )
                };
                if enc.out_queue.len() >= 64 {
                    enc.out_queue.pop_front();
                }
                enc.out_queue.push_back(datagram);
            }
        }

        if let Some((cb, ptr, mask, ud)) = notify {
            unsafe { cb(ptr as *mut OdinEncoder, mask, ud as *mut c_void) };
        }
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_encoder_pop(
        encoder: *mut OdinEncoder,
        out_datagram: *mut u8,
        out_datagram_length: *mut u32,
    ) -> OdinError {
        if !active() {
            fwd!(odin_encoder_pop, unsafe extern "C" fn(*mut OdinEncoder, *mut u8, *mut u32) -> OdinError, encoder, out_datagram, out_datagram_length);
            return OdinError::InitializationFailed;
        }
        if encoder.is_null() || out_datagram_length.is_null() {
            return err(OdinError::ArgumentNull, "encoder or out_datagram_length is null");
        }
        let id = unsafe { (*encoder).id };
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(enc) = s.encoders.get_mut(&id) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid encoder handle");
        };
        let Some(front) = enc.out_queue.front() else {
            unsafe { out_datagram_length.write(0) };
            return OdinError::NoData;
        };
        let cap = unsafe { *out_datagram_length } as usize;
        if out_datagram.is_null() || cap < front.len() {
            unsafe { out_datagram_length.write(front.len() as u32) };
            return err(OdinError::ArgumentTooSmall, "datagram buffer too small");
        }
        if let Some(pkt) = enc.out_queue.pop_front() {
            unsafe {
                std::ptr::copy_nonoverlapping(pkt.as_ptr(), out_datagram, pkt.len());
                out_datagram_length.write(pkt.len() as u32);
            }
        }
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_encoder_set_position(
        encoder: *mut OdinEncoder,
        channel_mask: u64,
        position: *const OdinPosition,
    ) -> OdinError {
        if !active() {
            fwd!(odin_encoder_set_position, unsafe extern "C" fn(*mut OdinEncoder, u64, *const OdinPosition) -> OdinError, encoder, channel_mask, position);
            return OdinError::InitializationFailed;
        }
        if encoder.is_null() || position.is_null() {
            return err(OdinError::ArgumentNull, "encoder or position is null");
        }
        let pos = unsafe { *position };
        if !pos.x.is_finite() || !pos.y.is_finite() || !pos.z.is_finite() {
            return err(OdinError::ArgumentOutOfBounds, "position contains NaN/Inf");
        }
        let id = unsafe { (*encoder).id };
        let notify = {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
            let Some(enc) = s.encoders.get_mut(&id) else {
                return err(OdinError::ArgumentInvalidHandle, "invalid encoder handle");
            };
            if enc.positions.len() >= 32 && !enc.positions.contains_key(&channel_mask) {
                return err(OdinError::AudioPositionLimitReached, "position limit reached");
            }
            enc.positions.insert(channel_mask, pos);
            enc.event_cb.and_then(|(cb, ud)| {
                ((enc.event_filter & (OdinAudioEvents::PositionsChanged as i32)) != 0)
                    .then_some((cb, enc.ptr, OdinAudioEvents::PositionsChanged as i32, ud))
            })
        };
        if let Some((cb, ptr, mask, ud)) = notify {
            unsafe { cb(ptr as *mut OdinEncoder, mask, ud as *mut c_void) };
        }
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_encoder_clear_position(encoder: *mut OdinEncoder, channel_mask: u64) -> OdinError {
        if !active() {
            fwd!(odin_encoder_clear_position, unsafe extern "C" fn(*mut OdinEncoder, u64) -> OdinError, encoder, channel_mask);
            return OdinError::InitializationFailed;
        }
        if encoder.is_null() {
            return err(OdinError::ArgumentNull, "encoder is null");
        }
        let id = unsafe { (*encoder).id };
        let notify = {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
            let Some(enc) = s.encoders.get_mut(&id) else {
                return err(OdinError::ArgumentInvalidHandle, "invalid encoder handle");
            };
            let removed = enc.positions.remove(&channel_mask).is_some();
            if removed {
                enc.event_cb.and_then(|(cb, ud)| {
                    ((enc.event_filter & (OdinAudioEvents::PositionsChanged as i32)) != 0)
                        .then_some((cb, enc.ptr, OdinAudioEvents::PositionsChanged as i32, ud))
                })
            } else {
                None
            }
        };
        if let Some((cb, ptr, mask, ud)) = notify {
            unsafe { cb(ptr as *mut OdinEncoder, mask, ud as *mut c_void) };
        }
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_encoder_is_silent(encoder: *mut OdinEncoder) -> bool {
        if !active() {
            fwd!(odin_encoder_is_silent, unsafe extern "C" fn(*mut OdinEncoder) -> bool, encoder);
            return true;
        }
        if encoder.is_null() {
            return true;
        }
        let id = unsafe { (*encoder).id };
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        s.encoders.get(&id).is_none_or(|e| e.is_silent)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_encoder_set_event_callback(
        encoder: *mut OdinEncoder,
        filter: i32,
        callback: Option<OdinEncoderEventCallback>,
        user_data: *mut c_void,
    ) -> OdinError {
        if !active() {
            fwd!(odin_encoder_set_event_callback, unsafe extern "C" fn(*mut OdinEncoder, i32, Option<OdinEncoderEventCallback>, *mut c_void) -> OdinError, encoder, filter, callback, user_data);
            return OdinError::InitializationFailed;
        }
        if encoder.is_null() {
            return err(OdinError::ArgumentNull, "encoder is null");
        }
        let id = unsafe { (*encoder).id };
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(enc) = s.encoders.get_mut(&id) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid encoder handle");
        };
        enc.event_filter = filter;
        enc.event_cb = callback.map(|cb| (cb, user_data as usize));
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_encoder_free(encoder: *mut OdinEncoder) {
        if !active() {
            fwd!(odin_encoder_free, unsafe extern "C" fn(*mut OdinEncoder), encoder);
            return;
        }
        if encoder.is_null() {
            return;
        }
        let id = unsafe { (*encoder).id };
        let pipe_ptr = {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
            s.encoders.remove(&id).map(|e| {
                let pipe_id = unsafe { (*(e.pipeline_ptr as *const OdinPipeline)).id };
                s.pipelines.remove(&pipe_id);
                e.pipeline_ptr
            })
        };
        if let Some(pp) = pipe_ptr {
            drop(unsafe { Box::from_raw(pp as *mut OdinPipeline) });
        }
        drop(unsafe { Box::from_raw(encoder) });
    }
}

// ---- Pipeline (17 exports) ----

fn insert_effect(
    pipeline: *const OdinPipeline,
    index: u32,
    kind: EffectKind,
    out_effect_id: *mut u32,
) -> OdinError {
    if pipeline.is_null() || out_effect_id.is_null() {
        return err(OdinError::ArgumentNull, "pipeline or out_effect_id is null");
    }
    let pid = unsafe { (*pipeline).id };
    let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
    let Some(pipe) = s.pipelines.get_mut(&pid) else {
        return err(OdinError::ArgumentInvalidHandle, "invalid pipeline handle");
    };
    let idx = index as usize;
    if idx > pipe.effects.len() {
        return err(OdinError::ArgumentOutOfBounds, "effect index out of bounds");
    }
    let eid = pipe.next_effect_id;
    pipe.next_effect_id = pipe.next_effect_id.wrapping_add(1).max(1);
    pipe.effects.insert(idx, EffectEntry { id: eid, kind });
    unsafe { out_effect_id.write(eid) };
    OdinError::Success
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_pipeline_insert_vad_effect(
        pipeline: *const OdinPipeline,
        index: u32,
        out_effect_id: *mut u32,
    ) -> OdinError {
        if !active() {
            fwd!(odin_pipeline_insert_vad_effect, unsafe extern "C" fn(*const OdinPipeline, u32, *mut u32) -> OdinError, pipeline, index, out_effect_id);
            return OdinError::InitializationFailed;
        }
        insert_effect(pipeline, index, EffectKind::Vad(OdinVadConfig::default()), out_effect_id)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_pipeline_get_vad_config(
        pipeline: *const OdinPipeline,
        effect_id: u32,
        out_config: *mut OdinVadConfig,
    ) -> OdinError {
        if !active() {
            fwd!(odin_pipeline_get_vad_config, unsafe extern "C" fn(*const OdinPipeline, u32, *mut OdinVadConfig) -> OdinError, pipeline, effect_id, out_config);
            return OdinError::InitializationFailed;
        }
        if pipeline.is_null() || out_config.is_null() {
            return err(OdinError::ArgumentNull, "pipeline or out_config is null");
        }
        let pid = unsafe { (*pipeline).id };
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(pipe) = s.pipelines.get(&pid) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid pipeline handle");
        };
        let Some(eff) = pipe.effects.iter().find(|e| e.id == effect_id) else {
            return err(OdinError::ArgumentInvalidId, "unknown effect id");
        };
        match eff.kind {
            EffectKind::Vad(cfg) => {
                unsafe { out_config.write(cfg) };
                OdinError::Success
            }
            _ => err(OdinError::InvalidEffect, "effect is not VAD"),
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_pipeline_set_vad_config(
        pipeline: *const OdinPipeline,
        effect_id: u32,
        config: *const OdinVadConfig,
    ) -> OdinError {
        if !active() {
            fwd!(odin_pipeline_set_vad_config, unsafe extern "C" fn(*const OdinPipeline, u32, *const OdinVadConfig) -> OdinError, pipeline, effect_id, config);
            return OdinError::InitializationFailed;
        }
        if pipeline.is_null() || config.is_null() {
            return err(OdinError::ArgumentNull, "pipeline or config is null");
        }
        let pid = unsafe { (*pipeline).id };
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(pipe) = s.pipelines.get_mut(&pid) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid pipeline handle");
        };
        let Some(eff) = pipe.effects.iter_mut().find(|e| e.id == effect_id) else {
            return err(OdinError::ArgumentInvalidId, "unknown effect id");
        };
        match &mut eff.kind {
            EffectKind::Vad(cfg) => {
                *cfg = unsafe { *config };
                OdinError::Success
            }
            _ => err(OdinError::InvalidEffect, "effect is not VAD"),
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_pipeline_insert_apm_effect(
        pipeline: *const OdinPipeline,
        index: u32,
        playback_sample_rate: u32,
        playback_stereo: bool,
        out_effect_id: *mut u32,
    ) -> OdinError {
        if !active() {
            fwd!(odin_pipeline_insert_apm_effect, unsafe extern "C" fn(*const OdinPipeline, u32, u32, bool, *mut u32) -> OdinError, pipeline, index, playback_sample_rate, playback_stereo, out_effect_id);
            return OdinError::InitializationFailed;
        }
        let _ = (playback_sample_rate, playback_stereo);
        insert_effect(pipeline, index, EffectKind::Apm(OdinApmConfig::default()), out_effect_id)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_pipeline_get_apm_config(
        pipeline: *const OdinPipeline,
        effect_id: u32,
        out_config: *mut OdinApmConfig,
    ) -> OdinError {
        if !active() {
            fwd!(odin_pipeline_get_apm_config, unsafe extern "C" fn(*const OdinPipeline, u32, *mut OdinApmConfig) -> OdinError, pipeline, effect_id, out_config);
            return OdinError::InitializationFailed;
        }
        if pipeline.is_null() || out_config.is_null() {
            return err(OdinError::ArgumentNull, "pipeline or out_config is null");
        }
        let pid = unsafe { (*pipeline).id };
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(pipe) = s.pipelines.get(&pid) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid pipeline handle");
        };
        let Some(eff) = pipe.effects.iter().find(|e| e.id == effect_id) else {
            return err(OdinError::ArgumentInvalidId, "unknown effect id");
        };
        match eff.kind {
            EffectKind::Apm(cfg) => {
                unsafe { out_config.write(cfg) };
                OdinError::Success
            }
            _ => err(OdinError::InvalidEffect, "effect is not APM"),
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_pipeline_set_apm_config(
        pipeline: *const OdinPipeline,
        effect_id: u32,
        config: *const OdinApmConfig,
    ) -> OdinError {
        if !active() {
            fwd!(odin_pipeline_set_apm_config, unsafe extern "C" fn(*const OdinPipeline, u32, *const OdinApmConfig) -> OdinError, pipeline, effect_id, config);
            return OdinError::InitializationFailed;
        }
        if pipeline.is_null() || config.is_null() {
            return err(OdinError::ArgumentNull, "pipeline or config is null");
        }
        let pid = unsafe { (*pipeline).id };
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(pipe) = s.pipelines.get_mut(&pid) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid pipeline handle");
        };
        let Some(eff) = pipe.effects.iter_mut().find(|e| e.id == effect_id) else {
            return err(OdinError::ArgumentInvalidId, "unknown effect id");
        };
        match &mut eff.kind {
            EffectKind::Apm(cfg) => {
                *cfg = unsafe { *config };
                OdinError::Success
            }
            _ => err(OdinError::InvalidEffect, "effect is not APM"),
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_pipeline_update_apm_playback(
        pipeline: *const OdinPipeline,
        effect_id: u32,
        samples: *const f32,
        samples_count: u32,
        delay_ms: u64,
    ) -> OdinError {
        if !active() {
            fwd!(odin_pipeline_update_apm_playback, unsafe extern "C" fn(*const OdinPipeline, u32, *const f32, u32, u64) -> OdinError, pipeline, effect_id, samples, samples_count, delay_ms);
            return OdinError::InitializationFailed;
        }
        let _ = (samples, samples_count, delay_ms);
        if pipeline.is_null() {
            return err(OdinError::ArgumentNull, "pipeline is null");
        }
        let pid = unsafe { (*pipeline).id };
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(pipe) = s.pipelines.get(&pid) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid pipeline handle");
        };
        let Some(eff) = pipe.effects.iter().find(|e| e.id == effect_id) else {
            return err(OdinError::ArgumentInvalidId, "unknown effect id");
        };
        match eff.kind {
            EffectKind::Apm(_) => OdinError::Success,
            _ => err(OdinError::InvalidEffect, "effect is not APM"),
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_pipeline_insert_vi_effect(
        pipeline: *const OdinPipeline,
        index: u32,
        out_effect_id: *mut u32,
    ) -> OdinError {
        if !active() {
            fwd!(odin_pipeline_insert_vi_effect, unsafe extern "C" fn(*const OdinPipeline, u32, *mut u32) -> OdinError, pipeline, index, out_effect_id);
            return OdinError::InitializationFailed;
        }
        insert_effect(pipeline, index, EffectKind::Vi(OdinViConfig::default()), out_effect_id)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_pipeline_get_vi_config(
        pipeline: *const OdinPipeline,
        effect_id: u32,
        out_config: *mut OdinViConfig,
    ) -> OdinError {
        if !active() {
            fwd!(odin_pipeline_get_vi_config, unsafe extern "C" fn(*const OdinPipeline, u32, *mut OdinViConfig) -> OdinError, pipeline, effect_id, out_config);
            return OdinError::InitializationFailed;
        }
        if pipeline.is_null() || out_config.is_null() {
            return err(OdinError::ArgumentNull, "pipeline or out_config is null");
        }
        let pid = unsafe { (*pipeline).id };
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(pipe) = s.pipelines.get(&pid) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid pipeline handle");
        };
        let Some(eff) = pipe.effects.iter().find(|e| e.id == effect_id) else {
            return err(OdinError::ArgumentInvalidId, "unknown effect id");
        };
        match eff.kind {
            EffectKind::Vi(cfg) => {
                unsafe { out_config.write(cfg) };
                OdinError::Success
            }
            _ => err(OdinError::InvalidEffect, "effect is not VI"),
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_pipeline_set_vi_config(
        pipeline: *const OdinPipeline,
        effect_id: u32,
        config: *const OdinViConfig,
    ) -> OdinError {
        if !active() {
            fwd!(odin_pipeline_set_vi_config, unsafe extern "C" fn(*const OdinPipeline, u32, *const OdinViConfig) -> OdinError, pipeline, effect_id, config);
            return OdinError::InitializationFailed;
        }
        if pipeline.is_null() || config.is_null() {
            return err(OdinError::ArgumentNull, "pipeline or config is null");
        }
        let pid = unsafe { (*pipeline).id };
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(pipe) = s.pipelines.get_mut(&pid) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid pipeline handle");
        };
        let Some(eff) = pipe.effects.iter_mut().find(|e| e.id == effect_id) else {
            return err(OdinError::ArgumentInvalidId, "unknown effect id");
        };
        match &mut eff.kind {
            EffectKind::Vi(cfg) => {
                *cfg = unsafe { *config };
                OdinError::Success
            }
            _ => err(OdinError::InvalidEffect, "effect is not VI"),
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_pipeline_insert_custom_effect(
        pipeline: *const OdinPipeline,
        index: u32,
        callback: Option<OdinCustomEffectCallback>,
        user_data: *const c_void,
        out_effect_id: *mut u32,
    ) -> OdinError {
        if !active() {
            fwd!(odin_pipeline_insert_custom_effect, unsafe extern "C" fn(*const OdinPipeline, u32, Option<OdinCustomEffectCallback>, *const c_void, *mut u32) -> OdinError, pipeline, index, callback, user_data, out_effect_id);
            return OdinError::InitializationFailed;
        }
        let Some(cb) = callback else {
            return err(OdinError::ArgumentNull, "callback is null");
        };
        insert_effect(
            pipeline,
            index,
            EffectKind::Custom {
                callback: cb,
                user_data: user_data as usize,
            },
            out_effect_id,
        )
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_pipeline_get_effect_id(
        pipeline: *const OdinPipeline,
        index: u32,
        out_effect_id: *mut u32,
    ) -> OdinError {
        if !active() {
            fwd!(odin_pipeline_get_effect_id, unsafe extern "C" fn(*const OdinPipeline, u32, *mut u32) -> OdinError, pipeline, index, out_effect_id);
            return OdinError::InitializationFailed;
        }
        if pipeline.is_null() || out_effect_id.is_null() {
            return err(OdinError::ArgumentNull, "pipeline or out_effect_id is null");
        }
        let pid = unsafe { (*pipeline).id };
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(pipe) = s.pipelines.get(&pid) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid pipeline handle");
        };
        let Some(eff) = pipe.effects.get(index as usize) else {
            return err(OdinError::ArgumentOutOfBounds, "effect index out of bounds");
        };
        unsafe { out_effect_id.write(eff.id) };
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_pipeline_get_effect_index(
        pipeline: *const OdinPipeline,
        effect_id: u32,
        out_index: *mut u32,
    ) -> OdinError {
        if !active() {
            fwd!(odin_pipeline_get_effect_index, unsafe extern "C" fn(*const OdinPipeline, u32, *mut u32) -> OdinError, pipeline, effect_id, out_index);
            return OdinError::InitializationFailed;
        }
        if pipeline.is_null() || out_index.is_null() {
            return err(OdinError::ArgumentNull, "pipeline or out_index is null");
        }
        let pid = unsafe { (*pipeline).id };
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(pipe) = s.pipelines.get(&pid) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid pipeline handle");
        };
        let Some(idx) = pipe.effects.iter().position(|e| e.id == effect_id) else {
            return err(OdinError::ArgumentInvalidId, "unknown effect id");
        };
        unsafe { out_index.write(idx as u32) };
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_pipeline_get_effect_type(
        pipeline: *const OdinPipeline,
        effect_id: u32,
        out_effect_type: *mut OdinEffectType,
    ) -> OdinError {
        if !active() {
            fwd!(odin_pipeline_get_effect_type, unsafe extern "C" fn(*const OdinPipeline, u32, *mut OdinEffectType) -> OdinError, pipeline, effect_id, out_effect_type);
            return OdinError::InitializationFailed;
        }
        if pipeline.is_null() || out_effect_type.is_null() {
            return err(OdinError::ArgumentNull, "pipeline or out_effect_type is null");
        }
        let pid = unsafe { (*pipeline).id };
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(pipe) = s.pipelines.get(&pid) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid pipeline handle");
        };
        let Some(eff) = pipe.effects.iter().find(|e| e.id == effect_id) else {
            return err(OdinError::ArgumentInvalidId, "unknown effect id");
        };
        let ty = match eff.kind {
            EffectKind::Vad(_) => OdinEffectType::Vad,
            EffectKind::Apm(_) => OdinEffectType::Apm,
            EffectKind::Vi(_) => OdinEffectType::Vi,
            EffectKind::Custom { .. } => OdinEffectType::Custom,
        };
        unsafe { out_effect_type.write(ty) };
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_pipeline_get_effect_count(pipeline: *const OdinPipeline) -> u32 {
        if !active() {
            fwd!(odin_pipeline_get_effect_count, unsafe extern "C" fn(*const OdinPipeline) -> u32, pipeline);
            return 0;
        }
        if pipeline.is_null() {
            return 0;
        }
        let pid = unsafe { (*pipeline).id };
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        s.pipelines.get(&pid).map_or(0, |p| p.effects.len() as u32)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_pipeline_move_effect(
        pipeline: *const OdinPipeline,
        effect_id: u32,
        new_index: usize,
    ) -> OdinError {
        if !active() {
            fwd!(odin_pipeline_move_effect, unsafe extern "C" fn(*const OdinPipeline, u32, usize) -> OdinError, pipeline, effect_id, new_index);
            return OdinError::InitializationFailed;
        }
        if pipeline.is_null() {
            return err(OdinError::ArgumentNull, "pipeline is null");
        }
        let pid = unsafe { (*pipeline).id };
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(pipe) = s.pipelines.get_mut(&pid) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid pipeline handle");
        };
        let Some(old_idx) = pipe.effects.iter().position(|e| e.id == effect_id) else {
            return err(OdinError::ArgumentInvalidId, "unknown effect id");
        };
        if new_index >= pipe.effects.len() {
            return err(OdinError::ArgumentOutOfBounds, "new_index out of bounds");
        }
        let entry = pipe.effects.remove(old_idx);
        pipe.effects.insert(new_index, entry);
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_pipeline_remove_effect(pipeline: *const OdinPipeline, effect_id: u32) -> OdinError {
        if !active() {
            fwd!(odin_pipeline_remove_effect, unsafe extern "C" fn(*const OdinPipeline, u32) -> OdinError, pipeline, effect_id);
            return OdinError::InitializationFailed;
        }
        if pipeline.is_null() {
            return err(OdinError::ArgumentNull, "pipeline is null");
        }
        let pid = unsafe { (*pipeline).id };
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(pipe) = s.pipelines.get_mut(&pid) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid pipeline handle");
        };
        let Some(idx) = pipe.effects.iter().position(|e| e.id == effect_id) else {
            return err(OdinError::ArgumentInvalidId, "unknown effect id");
        };
        pipe.effects.remove(idx);
        OdinError::Success
    }
}

// ---- Socket (4 exports) ----

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_socket_create(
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
        if room.is_null() || out_socket.is_null() {
            return err(OdinError::ArgumentNull, "room or out_socket is null");
        }
        let rid = unsafe { (*room).id };
        let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(room_ptr) = s.rooms.get(&rid).and_then(|r| (!r.closed).then_some(r.ptr)) else {
            return err(OdinError::Closed, "room is invalid or closed");
        };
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
        unsafe { out_socket.write(raw_sock) };
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_socket_info(socket: *mut OdinSocket, out_socket_info: *mut OdinSocketInfo) -> OdinError {
        if !active() {
            fwd!(odin_socket_info, unsafe extern "C" fn(*mut OdinSocket, *mut OdinSocketInfo) -> OdinError, socket, out_socket_info);
            return OdinError::InitializationFailed;
        }
        if socket.is_null() || out_socket_info.is_null() {
            return err(OdinError::ArgumentNull, "socket or out_socket_info is null");
        }
        let sid = unsafe { (*socket).id };
        let s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
        let Some(sk) = s.sockets.get(&sid) else {
            return err(OdinError::ArgumentInvalidHandle, "invalid socket handle");
        };
        unsafe {
            out_socket_info.write(OdinSocketInfo {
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
    unsafe extern "C" fn odin_socket_send(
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
            unsafe { std::slice::from_raw_parts(message, len) }
        };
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
    unsafe extern "C" fn odin_socket_reset(socket: *mut OdinSocket) -> OdinError {
        if !active() {
            fwd!(odin_socket_reset, unsafe extern "C" fn(*mut OdinSocket) -> OdinError, socket);
            return OdinError::InitializationFailed;
        }
        if socket.is_null() {
            return err(OdinError::ArgumentNull, "socket is null");
        }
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
    unsafe extern "C" fn odin_token_generator_create(
        access_key: *const c_char,
        out_token_generator: *mut *mut OdinTokenGenerator,
    ) -> OdinError {
        if !active() {
            fwd!(odin_token_generator_create, unsafe extern "C" fn(*const c_char, *mut *mut OdinTokenGenerator) -> OdinError, access_key, out_token_generator);
            return OdinError::InitializationFailed;
        }
        if out_token_generator.is_null() {
            return err(OdinError::ArgumentNull, "out_token_generator is null");
        }
        let key = unsafe { read_cstr(access_key) }
            .filter(|s| !s.is_empty())
            .unwrap_or_else(generate_access_key);
        let raw = Box::into_raw(Box::new(OdinTokenGenerator { access_key: key }));
        unsafe { out_token_generator.write(raw) };
        OdinError::Success
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_token_generator_free(token_generator: *mut OdinTokenGenerator) {
        if !active() {
            fwd!(odin_token_generator_free, unsafe extern "C" fn(*mut OdinTokenGenerator), token_generator);
            return;
        }
        if !token_generator.is_null() {
            drop(unsafe { Box::from_raw(token_generator) });
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_token_generator_get_access_key(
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
        let key = unsafe { &(*token_generator).access_key };
        write_u32_c_string(key, out_access_key, out_access_key_length)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_token_generator_get_key_id(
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
        let kid = access_key_id(unsafe { &(*token_generator).access_key });
        write_u32_c_string(&kid, out_key_id, out_key_id_length)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_token_generator_get_public_key(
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
        let pk = access_key_public(unsafe { &(*token_generator).access_key });
        write_u32_c_string(&pk, out_public_key, out_public_key_length)
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_token_generator_sign(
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
        let Some(body_str) = (unsafe { read_cstr(body) }) else {
            return err(OdinError::ArgumentInvalidString, "body is not valid UTF-8");
        };
        if json::Json::parse(&body_str).is_none() {
            return err(OdinError::ArgumentInvalidJson, "body is not valid JSON");
        }
        let jwt = sign_local_jwt(unsafe { &(*token_generator).access_key }, &body_str);
        write_u32_c_string(&jwt, out_token, out_token_length)
    }
}

// ---- Debug (2 exports) ----

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn odin_debug_dump_state(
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
    unsafe extern "C" fn odin_debug_set_logging_hook(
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

pub fn resolve(name: &str) -> Option<usize> {
    match name {
        "odin_initialize" => Some(odin_initialize as *const () as usize),
        "odin_shutdown" => Some(odin_shutdown as *const () as usize),
        "odin_error_get_last_error" => Some(odin_error_get_last_error as *const () as usize),
        "odin_error_reset_last_error" => Some(odin_error_reset_last_error as *const () as usize),
        "odin_room_create" => Some(odin_room_create as *const () as usize),
        "odin_room_close" => Some(odin_room_close as *const () as usize),
        "odin_room_get_name" => Some(odin_room_get_name as *const () as usize),
        "odin_room_get_connection_id" => Some(odin_room_get_connection_id as *const () as usize),
        "odin_room_get_connection_stats" => {
            Some(odin_room_get_connection_stats as *const () as usize)
        }
        "odin_room_resend_user_data" => Some(odin_room_resend_user_data as *const () as usize),
        "odin_room_send_rpc" => Some(odin_room_send_rpc as *const () as usize),
        "odin_room_send_loopback_rpc" => Some(odin_room_send_loopback_rpc as *const () as usize),
        "odin_room_send_datagram" => Some(odin_room_send_datagram as *const () as usize),
        "odin_room_free" => Some(odin_room_free as *const () as usize),
        "odin_decoder_create" => Some(odin_decoder_create as *const () as usize),
        "odin_decoder_get_pipeline" => Some(odin_decoder_get_pipeline as *const () as usize),
        "odin_decoder_push" => Some(odin_decoder_push as *const () as usize),
        "odin_decoder_pop" => Some(odin_decoder_pop as *const () as usize),
        "odin_decoder_get_stats" => Some(odin_decoder_get_stats as *const () as usize),
        "odin_decoder_get_active_channels" => {
            Some(odin_decoder_get_active_channels as *const () as usize)
        }
        "odin_decoder_get_positions" => Some(odin_decoder_get_positions as *const () as usize),
        "odin_decoder_is_silent" => Some(odin_decoder_is_silent as *const () as usize),
        "odin_decoder_set_event_callback" => {
            Some(odin_decoder_set_event_callback as *const () as usize)
        }
        "odin_decoder_free" => Some(odin_decoder_free as *const () as usize),
        "odin_encoder_create" => Some(odin_encoder_create as *const () as usize),
        "odin_encoder_create_ex" => Some(odin_encoder_create_ex as *const () as usize),
        "odin_encoder_get_pipeline" => Some(odin_encoder_get_pipeline as *const () as usize),
        "odin_encoder_push" => Some(odin_encoder_push as *const () as usize),
        "odin_encoder_pop" => Some(odin_encoder_pop as *const () as usize),
        "odin_encoder_set_position" => Some(odin_encoder_set_position as *const () as usize),
        "odin_encoder_clear_position" => Some(odin_encoder_clear_position as *const () as usize),
        "odin_encoder_is_silent" => Some(odin_encoder_is_silent as *const () as usize),
        "odin_encoder_set_event_callback" => {
            Some(odin_encoder_set_event_callback as *const () as usize)
        }
        "odin_encoder_free" => Some(odin_encoder_free as *const () as usize),
        "odin_pipeline_insert_vad_effect" => {
            Some(odin_pipeline_insert_vad_effect as *const () as usize)
        }
        "odin_pipeline_get_vad_config" => Some(odin_pipeline_get_vad_config as *const () as usize),
        "odin_pipeline_set_vad_config" => Some(odin_pipeline_set_vad_config as *const () as usize),
        "odin_pipeline_insert_apm_effect" => {
            Some(odin_pipeline_insert_apm_effect as *const () as usize)
        }
        "odin_pipeline_get_apm_config" => Some(odin_pipeline_get_apm_config as *const () as usize),
        "odin_pipeline_set_apm_config" => Some(odin_pipeline_set_apm_config as *const () as usize),
        "odin_pipeline_update_apm_playback" => {
            Some(odin_pipeline_update_apm_playback as *const () as usize)
        }
        "odin_pipeline_insert_vi_effect" => {
            Some(odin_pipeline_insert_vi_effect as *const () as usize)
        }
        "odin_pipeline_get_vi_config" => Some(odin_pipeline_get_vi_config as *const () as usize),
        "odin_pipeline_set_vi_config" => Some(odin_pipeline_set_vi_config as *const () as usize),
        "odin_pipeline_insert_custom_effect" => {
            Some(odin_pipeline_insert_custom_effect as *const () as usize)
        }
        "odin_pipeline_get_effect_id" => Some(odin_pipeline_get_effect_id as *const () as usize),
        "odin_pipeline_get_effect_index" => {
            Some(odin_pipeline_get_effect_index as *const () as usize)
        }
        "odin_pipeline_get_effect_type" => {
            Some(odin_pipeline_get_effect_type as *const () as usize)
        }
        "odin_pipeline_get_effect_count" => {
            Some(odin_pipeline_get_effect_count as *const () as usize)
        }
        "odin_pipeline_move_effect" => Some(odin_pipeline_move_effect as *const () as usize),
        "odin_pipeline_remove_effect" => Some(odin_pipeline_remove_effect as *const () as usize),
        "odin_socket_create" => Some(odin_socket_create as *const () as usize),
        "odin_socket_info" => Some(odin_socket_info as *const () as usize),
        "odin_socket_send" => Some(odin_socket_send as *const () as usize),
        "odin_socket_reset" => Some(odin_socket_reset as *const () as usize),
        "odin_token_generator_create" => Some(odin_token_generator_create as *const () as usize),
        "odin_token_generator_free" => Some(odin_token_generator_free as *const () as usize),
        "odin_token_generator_get_access_key" => {
            Some(odin_token_generator_get_access_key as *const () as usize)
        }
        "odin_token_generator_get_key_id" => {
            Some(odin_token_generator_get_key_id as *const () as usize)
        }
        "odin_token_generator_get_public_key" => {
            Some(odin_token_generator_get_public_key as *const () as usize)
        }
        "odin_token_generator_sign" => Some(odin_token_generator_sign as *const () as usize),
        "odin_debug_dump_state" => Some(odin_debug_dump_state as *const () as usize),
        "odin_debug_set_logging_hook" => Some(odin_debug_set_logging_hook as *const () as usize),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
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
}
