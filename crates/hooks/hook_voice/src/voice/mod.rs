//! Voice and data rooms on the LAN core, for the SDKs' voice chat (EOS RTC, see
//! eos/rtc.rs; PlayFab Party chat, see party/chat.rs). There is no voice server on a
//! LAN: a room is a core socket
//! `rtc:<room>` between the copies that joined it. Members announce themselves on the
//! control channel (join, here, leave); audio goes as Opus packets on an unreliable
//! channel (about 3 KB/s per speaker instead of 32 KB/s of raw PCM: it matters over the
//! internet, and to a host with many speakers), and room data (EOS_RTCData) on a
//! reliable one. A frame Opus can't take as it is (a rate or length outside Opus's) still
//! goes as raw 16-bit PCM. Each room keeps one encoder for what it sends and one decoder
//! per speaker it hears (`Opus`); a packet that won't decode is dropped, and a decoder
//! that fails on one starts over.
//!
//! Sound devices: when a game leaves microphone and speakers to the SDK (EOS's
//! default; "manual audio" off), PeerParty does the SDK's part with Windows' waveIn /
//! waveOut (winmm): the microphone at 16 kHz mono in 20 ms frames, sent only while it
//! carries voice (a level gate with a short hang-over), and the room's voices mixed in
//! stereo to the speakers, each at its own volume and place left to right (`set_pan`,
//! for Vivox's positional channels). Which microphone and speakers: the game's choice
//! through its SDK (endpoints.rs), else Windows' default communications devices; a
//! change of choice, or of the default the choice follows, moves the open device. The
//! microphone is opened only while a room wants to send, and closed when none does.
//! `PEERPARTY_VOICE=0` turns the devices off (rooms, data and game-supplied audio still
//! work).
//!
//! The microphone goes through Windows' Voice Capture DSP when it can (aec.rs): echo
//! cancellation against whatever the speakers play, noise suppression and automatic
//! gain, on the same devices. Without it (or with `PEERPARTY_VOICE_AEC=0`) the plain
//! waveIn path below is used.
//!
//! A room can also narrow who it sends to and hears (`set_filters`, for Party's chat
//! permissions), hand a speaker's audio to the game instead of the speakers
//! (`set_no_play`), and send data to chosen members (`send_data_to`). EOS uses none of
//! these, so its rooms behave as before.
//!
//! Who is in a room: whoever says so, among the players this one plays with (the LAN, a
//! room code). A public player is a stranger, and a room's name is no secret (it is a
//! lobby's id, which a search hands out), so one is only let in, and only told the room
//! exists, while the core vouches for them (`Lan::knows`: we invited them, or they are
//! in a lobby with us). `sweep` keeps that up to date as players come into lobbies and
//! leave them.
//!
//! The capture/playback loop is the classic double-buffered waveIn/waveOut
//! pattern from Microsoft's Waveform Audio documentation
//! (learn.microsoft.com/windows/win32/multimedia/waveform-audio).

pub(super) use peerparty_core::sync::traced::Mutex;
pub(super) use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
pub(super) use std::sync::LazyLock;
pub(super) use std::sync::atomic::{AtomicBool, Ordering};
pub(super) use std::time::{Duration, Instant};

pub(super) use peerparty_core::{Event, Lan, PeerId, SendResult};

pub(super) use crate::log;

#[cfg(windows)]
mod aec;
pub(crate) mod agora;
#[cfg(windows)]
mod com;
mod endpoints;
pub(crate) mod odin;
pub(crate) mod vivox;

pub use endpoints::{
    Choice, Endpoint, snapshot, start as watch_devices, version as devices_version,
};
// Vivox's device lists (voice/vivox/x64.rs; there's no 32-bit Vivox stand-in).
#[cfg(target_arch = "x86_64")]
pub use endpoints::{Side, chosen};

/// Windows `WAVEFORMATEX` (`mmreg.h` under `pshpack1.h`): 18 bytes with no tail padding.
#[cfg(windows)]
#[repr(C, packed(2))]
pub(super) struct WaveFormatEx {
    pub(super) format_tag: u16,
    pub(super) channels: u16,
    pub(super) samples_per_sec: u32,
    pub(super) avg_bytes_per_sec: u32,
    pub(super) block_align: u16,
    pub(super) bits_per_sample: u16,
    pub(super) cb_size: u16,
}

#[cfg(windows)]
const _: () =
    assert!(size_of::<WaveFormatEx>() == 18 && std::mem::offset_of!(WaveFormatEx, cb_size) == 16);

/// Deterministic, non-zero 32-bit FNV-1a hash used to map PeerIds and account strings to SDK UIDs.
pub(super) fn fnv1a_u32(bytes: impl IntoIterator<Item = u8>) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in bytes {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    if h == 0 { 1 } else { h }
}

/// Shared 50ms-debounced `patch_imports()` helper for x64 voice SDK `looked_up()` hooks.
#[cfg(target_arch = "x86_64")]
pub(super) fn debounced_patch_imports(
    done: &AtomicBool,
    sdk_base: &std::sync::atomic::AtomicUsize,
    last: &Mutex<Option<Instant>>,
) {
    if done.load(Ordering::Relaxed) || sdk_base.load(Ordering::Relaxed) == 0 {
        return;
    }
    {
        let mut guard = crate::sys::lock(last);
        if guard.is_some_and(|t| t.elapsed() < Duration::from_millis(50)) {
            return;
        }
        *guard = Some(Instant::now());
    }
    crate::swap::patch_imports();
    if crate::swap::importers_patched(sdk_base.load(Ordering::Relaxed)) > 0 {
        done.store(true, Ordering::Relaxed);
    }
}

/// Socket name prefix for voice room mesh channels.
pub const SOCKET_PREFIX: &str = "rtc:";
pub(super) const CH_CTRL: u8 = 0;
pub(super) const CH_AUDIO: u8 = 1;
pub(super) const CH_DATA: u8 = 2;
pub(super) const JOIN: u8 = 1;
pub(super) const HERE: u8 = 2;
pub(super) const LEAVE: u8 = 3;
/// Wire tag for uncompressed PCM voice frames.
pub const AUDIO: u8 = 4;
pub(super) const DATA: u8 = 5;
/// An Opus packet: rate (u32), channels (u8), samples per channel (u16), the packet.
pub const OPUS: u8 = 6;
/// A room's events waiting for the game: past this the oldest go (a game that never
/// takes them, or a player sending faster than it does).
pub(super) const EVENTS_MAX: usize = 4096;

/// Device format: 16 kHz mono, 20 ms frames.
pub const DEVICE_RATE: u32 = 16_000;
#[cfg(any(windows, test))]
pub(super) const FRAME: usize = 320;
/// A speaker stops "speaking" this long after its last frame.
pub(super) const SPEAKING_HOLD: Duration = Duration::from_millis(300);

/// Decoded PCM audio frame for a voice room.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    /// Sample rate in Hz.
    pub rate: u32,
    /// Number of interleaved audio channels.
    pub channels: u32,
    /// Interleaved samples, `frames * channels` of them.
    pub samples: Vec<i16>,
}

/// Event emitted for a joined voice room.
#[derive(Clone, Debug, PartialEq)]
pub enum RoomEvent {
    /// A peer joined the room.
    Joined(PeerId),
    /// A peer left the room.
    Left(PeerId),
    /// An audio frame arrived from a peer.
    Audio(PeerId, Frame),
    /// An opaque data message arrived from a peer.
    Data(PeerId, Vec<u8>),
    /// A peer's speaking indicator changed.
    Speaking(PeerId, bool),
}

pub(super) struct Room {
    members: BTreeSet<PeerId>,
    events: VecDeque<RoomEvent>,
    sending: bool,
    receiving: bool,
    muted: HashSet<PeerId>,
    data_sending: bool,
    /// The SDK's sound devices are PeerParty's (not "manual audio").
    device_in: bool,
    device_out: bool,
    volume_out: f32,
    /// Our own voice's volume as sent (EOS UpdateSendingVolume), 1 unchanged.
    volume_in: f32,
    peer_volume: HashMap<PeerId, f32>,
    /// Where each speaker sits, -1 (left) to 1 (right).
    peer_pan: HashMap<PeerId, f32>,
    heard: HashMap<PeerId, Instant>,
    /// Only these members get our audio (`None`: all of them).
    send_to: Option<HashSet<PeerId>>,
    /// Only these members' audio is taken in (`None`: all but `muted`).
    hear: Option<HashSet<PeerId>>,
    /// Members whose audio goes to the game only (events), not to the speakers.
    no_play: HashSet<PeerId>,
    /// When we last sent audio, for "talking" indicators.
    last_sent: Option<Instant>,
    /// Public players told of the room since they became known to us (see `sweep`).
    greeted: HashSet<PeerId>,
    /// Members the player blocked: no audio or data either way (EOS BlockParticipant).
    blocked: HashSet<PeerId>,
    opus: Opus,
}

mod devices;
mod opus;
#[cfg(test)]
mod tests;

#[cfg(any(windows, test))]
use opus::Gate;
use opus::encode_audio;
pub use opus::{Opus, decode_audio, pan_gains, resample, to_device, to_stereo};

impl Room {
    fn new(device_in: bool, device_out: bool) -> Room {
        Room {
            members: BTreeSet::new(),
            events: VecDeque::new(),
            sending: true,
            receiving: true,
            muted: HashSet::new(),
            data_sending: true,
            device_in,
            device_out,
            volume_out: 1.0,
            volume_in: 1.0,
            peer_volume: HashMap::new(),
            peer_pan: HashMap::new(),
            heard: HashMap::new(),
            send_to: None,
            hear: None,
            no_play: HashSet::new(),
            last_sent: None,
            greeted: HashSet::new(),
            blocked: HashSet::new(),
            opus: Opus::default(),
        }
    }

    /// Who gets our audio.
    fn audio_to(&self) -> Vec<PeerId> {
        self.members
            .iter()
            .copied()
            .filter(|p| {
                self.send_to.as_ref().is_none_or(|t| t.contains(p)) && !self.blocked.contains(p)
            })
            .collect()
    }

    /// Who gets the room's data.
    fn data_to(&self) -> Vec<PeerId> {
        self.members
            .iter()
            .copied()
            .filter(|p| !self.blocked.contains(p))
            .collect()
    }

    /// Whether a member's audio is taken in.
    fn hears(&self, p: PeerId) -> bool {
        self.receiving
            && self.hear.as_ref().is_none_or(|h| h.contains(&p))
            && !self.muted.contains(&p)
            && !self.blocked.contains(&p)
    }

    fn push_event(&mut self, ev: RoomEvent) {
        if self.events.len() >= EVENTS_MAX {
            self.events.pop_front();
        }
        self.events.push_back(ev);
    }

    fn peer_left(&mut self, peer: PeerId) -> bool {
        self.opus.forget(&peer);
        self.peer_volume.remove(&peer);
        self.peer_pan.remove(&peer);
        self.muted.remove(&peer);
        self.blocked.remove(&peer);
        self.no_play.remove(&peer);
        if self.heard.remove(&peer).is_some() {
            self.push_event(RoomEvent::Speaking(peer, false));
        }
        let left = self.members.remove(&peer);
        if left {
            self.push_event(RoomEvent::Left(peer));
        }
        left
    }
}

#[derive(Default)]
pub(super) struct State {
    rooms: HashMap<String, Room>,
    /// When `sweep` last ran.
    swept: Option<Instant>,
}

/// How often `sweep` looks at who the public players in and around the rooms are.
pub(super) const SWEEP_EVERY: Duration = Duration::from_millis(500);
/// An audio frame's sample rate and channel count as a peer may give them: anything a
/// microphone or a game's mixer produces, and nothing that makes resampling one frame
/// cost what a second of sound should.
pub(super) const RATES: std::ops::RangeInclusive<u32> = 8_000..=96_000;
pub(super) const MAX_CHANNELS: u32 = 8;

pub(super) static S: LazyLock<Mutex<State>> =
    LazyLock::new(|| Mutex::new("voice.s", Default::default()));

pub(super) fn socket(room: &str) -> String {
    format!("{SOCKET_PREFIX}{room}")
}

/// The player's own switches from the overlay, over every room of every SDK: their
/// microphone off (nothing they say goes out), and players they don't want to hear.
pub(super) static MIC_OFF: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
pub(super) static PLAYER_MUTED: LazyLock<Mutex<HashSet<PeerId>>> =
    LazyLock::new(|| Mutex::new("voice.player_muted", Default::default()));

/// The overlay's microphone switch.
pub fn set_mic(on: bool) {
    MIC_OFF.store(!on, std::sync::atomic::Ordering::Relaxed);
}

/// Returns whether the overlay microphone switch is enabled.
pub fn mic_on() -> bool {
    !MIC_OFF.load(std::sync::atomic::Ordering::Relaxed)
}

/// The overlay's "Mute their voice" for `peer`.
pub fn set_player_muted(peer: PeerId, muted: bool) {
    {
        let mut m = crate::sys::lock(&PLAYER_MUTED);
        if muted {
            if m.len() < 1024 {
                m.insert(peer);
            }
        } else {
            m.remove(&peer);
        }
    }
    if muted {
        devices::drop_peer(peer);
    }
}

/// Returns whether `peer` is muted via the overlay.
pub fn player_muted(peer: PeerId) -> bool {
    crate::sys::lock(&PLAYER_MUTED).contains(&peer)
}

#[cfg(target_pointer_width = "64")]
pub(crate) use crate::sys::lock_order::lock_sdk;

/// Whether any voice room is joined (the overlay shows its voice switches then).
pub fn in_use() -> bool {
    !crate::sys::lock(&S).rooms.is_empty()
}

/// Returns whether voice capture and playback devices are permitted for this copy.
pub fn devices_allowed() -> bool {
    crate::config::HookConfig::global().net.voice != Some(false) && !quiet_copy()
}

/// A split-screen session's copies share one microphone and one set of speakers: the
/// first player's copy speaks and listens for the PC. The others don't open the devices,
/// send no voice (a game reading the microphone itself would send the same voice again)
/// and play none (it would come out of the same speakers again, and feed back into the
/// microphone); their rooms, data and who's speaking still work.
pub(super) fn quiet_copy() -> bool {
    #[cfg(windows)]
    {
        crate::window::session_slot().is_some_and(|s| s != 0)
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Whether `peer`'s voice is this PC's own already: another copy in the same
/// split-screen session, in the same room as the player.
pub(super) fn same_room_here(peer: PeerId) -> bool {
    #[cfg(windows)]
    {
        crate::window::session_slot().is_some() && crate::ipc::on_this_pc(peer)
    }
    #[cfg(not(windows))]
    {
        let _ = peer;
        false
    }
}

pub(super) fn send(
    lan: &Lan,
    peer: PeerId,
    room: &str,
    ch: u8,
    data: &[u8],
    reliable: bool,
) -> SendResult {
    lan.send(
        peer,
        &socket(room),
        ch,
        data,
        peerparty_core::SendOpts::reliable(reliable).with_allow_delayed(reliable),
    )
}

/// Joins `room` and tells every LAN player; the ones in it answer.
pub fn join(lan: &Lan, room: &str, device_in: bool, device_out: bool) {
    {
        let mut s = crate::sys::lock(&S);
        if s.rooms.contains_key(room) {
            return;
        }
        s.rooms.insert(
            room.to_string(),
            Room::new(
                device_in && devices_allowed(),
                device_out && devices_allowed(),
            ),
        );
    }
    for (peer, _) in lan.peers() {
        // A stranger hears of the room from `sweep`, once there is reason to tell them.
        if !matches!(
            lan.peer_trust(peer),
            Some(peerparty_core::Trust::Lan | peerparty_core::Trust::Room)
        ) {
            continue;
        }
        // Also answers a room channel the peer asked for while nobody here listened.
        lan.accept(peer, &socket(room));
        send(lan, peer, room, CH_CTRL, &[JOIN], true);
    }
    crate::sys::lock(&S).swept = None;
    log!(
        "voice joined room {room} (devices: in={device_in} out={device_out}, allowed={})",
        devices_allowed()
    );
    #[cfg(windows)]
    if quiet_copy() {
        log!(
            "voice: split-screen player {}: the PC's microphone and speakers are player 1's; this copy sends and plays no voice",
            crate::window::session_slot().unwrap_or(0) + 1
        );
    }
    devices::update();
}

/// Leaves `room`, notifying current members and dropping device state.
pub fn leave(lan: &Lan, room: &str) -> bool {
    let Some(r) = crate::sys::lock(&S).rooms.remove(room) else {
        return false;
    };
    for peer in &r.members {
        send(lan, *peer, room, CH_CTRL, &[LEAVE], true);
    }
    log!("voice left room {room}");
    devices::drop_room(room);
    devices::update();
    true
}

/// Returns whether this process has joined `room`.
pub fn joined(room: &str) -> bool {
    crate::sys::lock(&S).rooms.contains_key(room)
}

/// Returns the names of all currently joined voice rooms.
pub fn rooms() -> Vec<String> {
    crate::sys::lock(&S).rooms.keys().cloned().collect()
}

/// Returns the peers currently present in `room`.
pub fn members(room: &str) -> Vec<PeerId> {
    crate::sys::lock(&S)
        .rooms
        .get(room)
        .map(|r| r.members.iter().copied().collect())
        .unwrap_or_default()
}

pub(super) fn with_room<T>(room: &str, f: impl FnOnce(&mut Room) -> T) -> Option<T> {
    crate::sys::lock(&S).rooms.get_mut(room).map(f)
}

/// Enables or disables outgoing audio transmission in `room`.
pub fn set_sending(room: &str, on: bool) -> bool {
    let r = with_room(room, |r| r.sending = on).is_some();
    devices::update();
    r
}

/// Audio from one participant (or everyone, `None`) on or off.
pub fn set_receiving(room: &str, peer: Option<PeerId>, on: bool) -> bool {
    let ok = with_room(room, |r| match peer {
        None => r.receiving = on,
        Some(p) if on => {
            r.muted.remove(&p);
        }
        Some(p) => {
            r.muted.insert(p);
        }
    })
    .is_some();
    if ok && !on {
        match peer {
            Some(p) => devices::drop_room_peer(room, p),
            None => devices::drop_room(room),
        }
    }
    ok
}

/// A participant blocked or unblocked: blocked, nothing goes either way between us,
/// audio or data (EOS's BlockParticipant), unlike muting, which only stops what we hear.
pub fn set_blocked(room: &str, peer: PeerId, on: bool) -> bool {
    let ok = with_room(room, |r| {
        if on {
            r.blocked.insert(peer);
        } else {
            r.blocked.remove(&peer);
        }
    })
    .is_some();
    if ok && on {
        devices::drop_room_peer(room, peer);
    }
    ok
}

/// Enables or disables outgoing data channel messages in `room`.
pub fn set_data_sending(room: &str, on: bool) -> bool {
    with_room(room, |r| r.data_sending = on).is_some()
}

/// Whether PeerParty runs the microphone and speakers for this room (still subject to
/// `PEERPARTY_VOICE`).
pub fn set_devices(room: &str, device_in: bool, device_out: bool) -> bool {
    let changed = with_room(room, |r| {
        let (i, o) = (
            device_in && devices_allowed(),
            device_out && devices_allowed(),
        );
        let changed = r.device_in != i || r.device_out != o;
        r.device_in = i;
        r.device_out = o;
        changed
    });
    if changed == Some(true) {
        log!(
            "voice room {room}: devices in={device_in} out={device_out} (allowed={})",
            devices_allowed()
        );
    }
    devices::update();
    changed.is_some()
}

/// Narrows who gets our audio and whose audio we take in (`None`: everyone).
pub fn set_filters(
    room: &str,
    send_to: Option<HashSet<PeerId>>,
    hear: Option<HashSet<PeerId>>,
) -> bool {
    with_room(room, |r| {
        r.send_to = send_to;
        r.hear = hear;
    })
    .is_some()
}

/// Members whose audio the game takes itself (room events only, no speakers).
pub fn set_no_play(room: &str, peers: HashSet<PeerId>) -> bool {
    with_room(room, |r| r.no_play = peers).is_some()
}

/// Whether we sent audio to the room in the last moment.
pub fn talking(room: &str) -> bool {
    with_room(room, |r| {
        r.last_sent.is_some_and(|t| t.elapsed() <= SPEAKING_HOLD)
    })
    .unwrap_or(false)
}

/// Speaker volume (EOS: 0-100, 50 = unchanged), for a participant or the whole room.
pub fn set_volume(room: &str, peer: Option<PeerId>, volume: f32) -> bool {
    let v = if volume.is_finite() {
        (volume / 50.0).clamp(0.0, 2.0)
    } else {
        1.0
    };
    with_room(room, |r| match peer {
        None => r.volume_out = v,
        Some(p) => {
            r.peer_volume.insert(p, v);
        }
    })
    .is_some()
}

/// Our voice's volume as sent to the room (EOS: 0-100, 50 = unchanged).
pub fn set_sending_volume(room: &str, volume: f32) -> bool {
    let v = if volume.is_finite() {
        (volume / 50.0).clamp(0.0, 2.0)
    } else {
        1.0
    };
    with_room(room, |r| r.volume_in = v).is_some()
}

/// Samples scaled by `gain`, held to 16 bits.
pub(super) fn scaled(samples: &[i16], gain: f32) -> Vec<i16> {
    samples
        .iter()
        .map(|&s| {
            (s as f32 * gain)
                .round()
                .clamp(i16::MIN as f32, i16::MAX as f32) as i16
        })
        .collect()
}

/// Where a participant's voice plays, from -1 (all left) through 0 (both sides alike)
/// to 1 (all right). (Vivox's positional channels; there's no 32-bit Vivox stand-in.)
pub fn set_pan(room: &str, peer: PeerId, pan: f32) -> bool {
    let pan = if pan.is_finite() {
        pan.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    with_room(room, |r| {
        r.peer_pan.insert(peer, pan);
    })
    .is_some()
}

/// The game's choice of microphone (`output` false) or speakers, for every room.
pub fn choose_device(output: bool, c: Choice) {
    endpoints::choose(output, c);
}

/// Sends a frame the game (or the microphone) produced to the room. False if not in it.
pub fn send_audio(lan: &Lan, room: &str, frame: &Frame) -> bool {
    let (members, gain) = {
        let s = crate::sys::lock(&S);
        let Some(r) = s.rooms.get(room) else {
            return false;
        };
        if !r.sending || !mic_on() || quiet_copy() {
            return true;
        }
        // The session's other copies are in the room with the player already.
        let to: Vec<PeerId> = r
            .audio_to()
            .into_iter()
            .filter(|p| !same_room_here(*p))
            .collect();
        (to, r.volume_in)
    };
    let scaled_frame;
    let frame = if (gain - 1.0).abs() < f32::EPSILON {
        frame
    } else {
        scaled_frame = Frame {
            rate: frame.rate,
            channels: frame.channels,
            samples: scaled(&frame.samples, gain),
        };
        &scaled_frame
    };
    let opus = with_room(room, |r| {
        r.last_sent = Some(Instant::now());
        // Nobody to send it to: the encoder isn't run.
        if members.is_empty() {
            None
        } else {
            r.opus.encode(frame)
        }
    })
    .flatten();
    let msg = opus.unwrap_or_else(|| encode_audio(frame));
    for p in members {
        send(lan, p, room, CH_AUDIO, &msg, false);
    }
    true
}

/// Broadcasts an opaque data payload to peers in `room` when data sending is enabled.
pub fn send_data(lan: &Lan, room: &str, data: &[u8]) -> bool {
    let members = {
        let s = crate::sys::lock(&S);
        let Some(r) = s.rooms.get(room) else {
            return false;
        };
        if !r.data_sending {
            return true;
        }
        r.data_to()
    };
    let mut msg = Vec::with_capacity(data.len() + 1);
    msg.push(DATA);
    msg.extend_from_slice(data);
    for p in members {
        send(lan, p, room, CH_DATA, &msg, true);
    }
    true
}

/// Room data to chosen players, members yet or not (their room may still be
/// announcing itself). False if we're not in the room.
pub fn send_data_to(lan: &Lan, room: &str, peers: &[PeerId], data: &[u8]) -> bool {
    let Some((data_sending, blocked)) = with_room(room, |r| (r.data_sending, r.blocked.clone()))
    else {
        return false;
    };
    if !data_sending {
        return true;
    }
    let mut msg = Vec::with_capacity(data.len() + 1);
    msg.push(DATA);
    msg.extend_from_slice(data);
    for p in peers.iter().filter(|p| !blocked.contains(p)) {
        send(lan, *p, room, CH_DATA, &msg, true);
    }
    true
}

/// Plays audio the game mixed itself (Party's render stream) on the speakers, when a
/// room has them open; stereo stays stereo.
pub fn play_local(f: &Frame, gain: f32) {
    devices::play("", PeerId([0; 16]), f, [gain, gain]);
}

/// Core events: room sockets are always accepted; players who leave the LAN leave rooms.
pub fn on_event(lan: &Lan, ev: &Event) {
    match ev {
        Event::ChanRequest { peer, socket } if socket.starts_with(SOCKET_PREFIX) => {
            if lan.knows(*peer) {
                lan.accept(*peer, socket);
            }
        }
        // A player met after we joined a room hasn't heard our join: tell them now (two
        // copies that each joined before meeting would otherwise never see each other).
        // A stranger hears of it from `sweep`.
        Event::PeerJoined(peer)
            if matches!(
                lan.peer_trust(*peer),
                Some(peerparty_core::Trust::Lan | peerparty_core::Trust::Room)
            ) =>
        {
            let rooms: Vec<String> = crate::sys::lock(&S).rooms.keys().cloned().collect();
            for room in rooms {
                lan.accept(*peer, &socket(&room));
                send(lan, *peer, &room, CH_CTRL, &[JOIN], true);
            }
        }
        Event::PeerLeft(peer) => {
            let mut s = crate::sys::lock(&S);
            for r in s.rooms.values_mut() {
                r.greeted.remove(peer);
                r.peer_left(*peer);
            }
            drop(s);
            devices::drop_peer(*peer);
        }
        _ => {}
    }
}

/// Public players and the rooms, every `SWEEP_EVERY`: one the core no longer vouches
/// for (they left the lobby we shared, or we did) is out of every room; one it has
/// come to vouch for is told of each room, as a LAN player is on arriving. Their
/// answer, or their own join, makes them a member.
pub(super) fn sweep(lan: &Lan) {
    {
        let mut s = crate::sys::lock(&S);
        if s.rooms.is_empty() || s.swept.is_some_and(|t| t.elapsed() < SWEEP_EVERY) {
            return;
        }
        s.swept = Some(Instant::now());
    }
    let strangers: Vec<(PeerId, bool)> = lan
        .peers()
        .into_iter()
        .filter(|(p, _)| lan.peer_trust(*p) == Some(peerparty_core::Trust::Public))
        .map(|(p, _)| (p, lan.knows(p)))
        .collect();
    if strangers.is_empty() {
        return;
    }
    let mut greet = Vec::new();
    let mut evicted = Vec::new();
    {
        let mut s = crate::sys::lock(&S);
        for (name, r) in s.rooms.iter_mut() {
            for (p, known) in &strangers {
                if !known {
                    r.greeted.remove(p);
                    if r.peer_left(*p) {
                        evicted.push((name.clone(), *p));
                    }
                } else if r.greeted.insert(*p) && !r.members.contains(p) {
                    greet.push((name.clone(), *p));
                }
            }
        }
    }
    for (room, p) in evicted {
        devices::drop_room_peer(&room, p);
    }
    for (room, p) in greet {
        lan.accept(p, &socket(&room));
        send(lan, p, &room, CH_CTRL, &[JOIN], true);
    }
}

/// Moves arrived room traffic into each room's events.
pub fn pump(lan: &Lan) {
    sweep(lan);
    // Whether each sender is someone a room takes anything from, asked once a pass.
    let mut known: HashMap<PeerId, bool> = HashMap::new();
    while let Some(p) = lan.receive_where(None, |s| s.starts_with(SOCKET_PREFIX)) {
        let room = &p.socket[SOCKET_PREFIX.len()..];
        let Some(&kind) = p.data.first() else {
            continue;
        };
        // Saying "join", or sending audio, used to be all it took to be sent the
        // room's microphones.
        if kind != LEAVE && !*known.entry(p.peer).or_insert_with(|| lan.knows(p.peer)) {
            continue;
        }
        let mut reply = false;
        let mut left = false;
        {
            let mut s = crate::sys::lock(&S);
            let Some(r) = s.rooms.get_mut(room) else {
                continue;
            };
            match kind {
                JOIN | HERE => {
                    if r.members.insert(p.peer) {
                        r.push_event(RoomEvent::Joined(p.peer));
                    }
                    reply = kind == JOIN;
                }
                LEAVE => {
                    left = r.peer_left(p.peer);
                }
                AUDIO | OPUS => {
                    if !r.members.contains(&p.peer) {
                        r.members.insert(p.peer);
                        r.push_event(RoomEvent::Joined(p.peer));
                    }
                    if same_room_here(p.peer) {
                        // Another copy of this session: its player is in the room here.
                    } else if quiet_copy() {
                        // Player 1's copy plays it: who's speaking is all this one shows.
                        if r.hears(p.peer)
                            && !player_muted(p.peer)
                            && r.heard.insert(p.peer, Instant::now()).is_none()
                        {
                            r.push_event(RoomEvent::Speaking(p.peer, true));
                        }
                    } else if r.hears(p.peer) && !player_muted(p.peer) {
                        let f = if kind == OPUS {
                            r.opus.decode(p.peer, &p.data)
                        } else {
                            decode_audio(&p.data)
                        };
                        if let Some(f) = f {
                            if r.heard.insert(p.peer, Instant::now()).is_none() {
                                r.push_event(RoomEvent::Speaking(p.peer, true));
                            }
                            if r.device_out && !r.no_play.contains(&p.peer) {
                                let gain = r.volume_out
                                    * r.peer_volume.get(&p.peer).copied().unwrap_or(1.0);
                                let [left, right] =
                                    pan_gains(r.peer_pan.get(&p.peer).copied().unwrap_or(0.0));
                                devices::play(room, p.peer, &f, [gain * left, gain * right]);
                            }
                            r.push_event(RoomEvent::Audio(p.peer, f));
                        }
                    }
                }
                DATA if r.blocked.contains(&p.peer) => {}
                DATA => r.push_event(RoomEvent::Data(p.peer, p.data[1..].to_vec())),
                _ => {}
            }
        }
        if left {
            devices::drop_room_peer(room, p.peer);
        }
        if reply {
            send(lan, p.peer, room, CH_CTRL, &[HERE], true);
        }
    }
    let now = Instant::now();
    let mut s = crate::sys::lock(&S);
    for r in s.rooms.values_mut() {
        let quiet: Vec<PeerId> = r
            .heard
            .iter()
            .filter(|(_, t)| now.duration_since(**t) > SPEAKING_HOLD)
            .map(|(p, _)| *p)
            .collect();
        for p in quiet {
            r.heard.remove(&p);
            r.push_event(RoomEvent::Speaking(p, false));
        }
    }
}

/// The room's events since the last call, oldest first.
pub fn take(room: &str) -> Vec<RoomEvent> {
    with_room(room, |r| r.events.drain(..).collect()).unwrap_or_default()
}

#[cfg(test)]
mod idle_wait_tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn park_while_unwanted_runs_idle_hook_once_and_wakes_immediately() {
        let wake = Arc::new(devices::WakeSignal::new("test.park_while_unwanted"));
        let want = Arc::new(AtomicBool::new(false));
        let clears = Arc::new(AtomicUsize::new(0));
        let w = Arc::clone(&wake);
        let flag = Arc::clone(&want);
        let c = Arc::clone(&clears);
        let waiter = std::thread::spawn(move || {
            devices::park_while_unwanted(&flag, &w, || {
                c.fetch_add(1, Ordering::Relaxed);
            });
        });

        // Stays parked when `want` remains false without re-running the idle hook.
        std::thread::sleep(Duration::from_millis(25));
        assert_eq!(clears.load(Ordering::Relaxed), 1);
        // Unrelated notify while still false must keep parking.
        wake.notify();
        std::thread::sleep(Duration::from_millis(15));
        assert_eq!(clears.load(Ordering::Relaxed), 1);

        let start = Instant::now();
        want.store(true, Ordering::Relaxed);
        wake.notify();
        assert!(waiter.join().is_ok());
        assert!(
            start.elapsed() < Duration::from_millis(100),
            "expected immediate wakeup when want flips true"
        );
        assert_eq!(clears.load(Ordering::Relaxed), 1);
    }
}
