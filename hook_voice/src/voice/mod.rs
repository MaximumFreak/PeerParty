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

use peerparty_core::sync::traced::Mutex;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use peerparty_core::{Event, Lan, PeerId, SendResult};

use crate::log;

mod aec;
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

pub const SOCKET_PREFIX: &str = "rtc:";
const CH_CTRL: u8 = 0;
const CH_AUDIO: u8 = 1;
const CH_DATA: u8 = 2;
const JOIN: u8 = 1;
const HERE: u8 = 2;
const LEAVE: u8 = 3;
pub const AUDIO: u8 = 4;
const DATA: u8 = 5;
/// An Opus packet: rate (u32), channels (u8), samples per channel (u16), the packet.
pub const OPUS: u8 = 6;
/// A room's events waiting for the game: past this the oldest go (a game that never
/// takes them, or a player sending faster than it does).
const EVENTS_MAX: usize = 4096;

/// Device format: 16 kHz mono, 20 ms frames.
pub const DEVICE_RATE: u32 = 16_000;
const FRAME: usize = 320;
/// A speaker stops "speaking" this long after its last frame.
const SPEAKING_HOLD: Duration = Duration::from_millis(300);

#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub rate: u32,
    pub channels: u32,
    /// Interleaved samples, `frames * channels` of them.
    pub samples: Vec<i16>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RoomEvent {
    Joined(PeerId),
    Left(PeerId),
    Audio(PeerId, Frame),
    Data(PeerId, Vec<u8>),
    Speaking(PeerId, bool),
}

struct Room {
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

/// A room's Opus state: the encoder for what we send (for one format at a time) and a
/// decoder for each speaker's format, while they're in the room. Boxed: each is large,
/// and the table moves its entries as it grows.
#[derive(Default)]
pub struct Opus {
    enc: Option<((u32, u32), Box<rusty_opus::OpusEncoder>)>,
    dec: HashMap<PeerId, ((u32, u32), Box<rusty_opus::OpusDecoder>)>,
}

/// Opus's rates, and a frame's length (samples per channel) when it's one Opus takes:
/// 2.5, 5, 10, 20, 40 or 60 ms.
const OPUS_RATES: [u32; 5] = [8_000, 12_000, 16_000, 24_000, 48_000];

fn opus_takes(f: &Frame) -> Option<usize> {
    if !(1..=2).contains(&f.channels) || !f.samples.len().is_multiple_of(f.channels as usize) {
        return None;
    }
    opus_length(f.rate, f.samples.len() / f.channels as usize)
}

/// `n` samples a channel, when Opus has a frame that long at `rate`.
fn opus_length(rate: u32, n: usize) -> Option<usize> {
    if !OPUS_RATES.contains(&rate) {
        return None;
    }
    let per_ms = rate as usize / 1000;
    [
        per_ms * 5 / 2,
        per_ms * 5,
        per_ms * 10,
        per_ms * 20,
        per_ms * 40,
        per_ms * 60,
    ]
    .contains(&n)
    .then_some(n)
}

/// What a voice frame is sent at: wideband voice at 24 kb/s, more for 48 kHz and stereo.
fn opus_bitrate(rate: u32, channels: u32) -> i32 {
    let mono = if rate >= 24_000 {
        32_000
    } else if rate >= 16_000 {
        24_000
    } else {
        16_000
    };
    if channels == 2 { mono * 3 / 2 } else { mono }
}

impl Opus {
    /// A speaker left the room: their decoder goes (kept, the room's 64 would fill with
    /// players long gone, and no one new would be heard).
    fn forget(&mut self, peer: &PeerId) {
        self.dec.remove(peer);
    }

    /// A frame as an OPUS message, when Opus takes it.
    fn encode(&mut self, f: &Frame) -> Option<Vec<u8>> {
        let n = opus_takes(f)?;
        let shape = (f.rate, f.channels);
        if self.enc.as_ref().is_none_or(|(s, _)| *s != shape) {
            let mut e = rusty_opus::OpusEncoder::new(
                f.rate as i32,
                f.channels as usize,
                rusty_opus::Application::Voip,
            )
            .ok()?;
            e.bitrate_bps = opus_bitrate(f.rate, f.channels);
            self.enc = Some((shape, Box::new(e)));
        }
        let (_, e) = self.enc.as_mut()?;
        let mut out = vec![0u8; 8 + 1275 * 3];
        out[0] = OPUS;
        out[1..5].copy_from_slice(&f.rate.to_le_bytes());
        out[5] = f.channels as u8;
        out[6..8].copy_from_slice(&(n as u16).to_le_bytes());
        let pcm: Vec<f32> = f.samples.iter().map(|s| f32::from(*s) / 32768.0).collect();
        let len = match e.encode(&pcm, n, &mut out[8..]) {
            Ok(len) => len,
            Err(_) => {
                self.enc = None;
                return None;
            }
        };
        out.truncate(8 + len);
        Some(out)
    }

    /// A speaker's OPUS message as a frame. Anything off (a format or length Opus has
    /// no such frame of, no packet at all, a packet that won't decode) is dropped; a
    /// decoder that failed starts over with the next packet.
    pub fn decode(&mut self, from: PeerId, b: &[u8]) -> Option<Frame> {
        // An empty packet would be a lost one to the decoder (it would make one up).
        if b.len() <= 8 || b[0] != OPUS {
            return None;
        }
        let rate = u32::from_le_bytes(b[1..5].try_into().ok()?);
        let channels = b[5] as u32;
        let n = u16::from_le_bytes([b[6], b[7]]) as usize;
        // Checked from the header alone: a stranger's 8 bytes don't get a buffer made.
        if !(1..=2).contains(&channels) || opus_length(rate, n).is_none() {
            return None;
        }
        let shape = (rate, channels);
        if self.dec.get(&from).is_none_or(|(s, _)| *s != shape) {
            if self.dec.len() >= 64 && !self.dec.contains_key(&from) {
                crate::log_throttled!(1, |n| {
                    crate::log!(
                        "voice: a room already decodes 64 speakers: another one isn't heard ({n} packet(s) so far)"
                    );
                });
                return None;
            }
            let d = rusty_opus::OpusDecoder::new(rate as i32, channels as usize).ok()?;
            self.dec.insert(from, (shape, Box::new(d)));
        }
        let (_, d) = self.dec.get_mut(&from)?;
        let mut pcm = vec![0f32; n * channels as usize];
        // A decoder is someone else's code reading a stranger's bytes: if it ever
        // panics on one (it is written not to), that stays with this packet.
        let got = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            d.decode(&b[8..], n, &mut pcm)
        }));
        match got {
            Ok(Ok(got)) if got == n => {
                let samples = pcm
                    .iter()
                    .map(|s| (s * 32768.0).clamp(-32768.0, 32767.0) as i16)
                    .collect();
                Some(Frame {
                    rate,
                    channels,
                    samples,
                })
            }
            Ok(_) => None,
            Err(_) => {
                self.dec.remove(&from);
                None
            }
        }
    }
}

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
struct State {
    rooms: HashMap<String, Room>,
    /// When `sweep` last ran.
    swept: Option<Instant>,
}

/// How often `sweep` looks at who the public players in and around the rooms are.
const SWEEP_EVERY: Duration = Duration::from_millis(500);
/// An audio frame's sample rate and channel count as a peer may give them: anything a
/// microphone or a game's mixer produces, and nothing that makes resampling one frame
/// cost what a second of sound should.
const RATES: std::ops::RangeInclusive<u32> = 8_000..=96_000;
const MAX_CHANNELS: u32 = 8;

static S: LazyLock<Mutex<State>> = LazyLock::new(|| Mutex::new("voice.s", Default::default()));

fn socket(room: &str) -> String {
    format!("{SOCKET_PREFIX}{room}")
}

/// The player's own switches from the overlay, over every room of every SDK: their
/// microphone off (nothing they say goes out), and players they don't want to hear.
static MIC_OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static PLAYER_MUTED: LazyLock<Mutex<HashSet<PeerId>>> =
    LazyLock::new(|| Mutex::new("voice.player_muted", Default::default()));

/// The overlay's microphone switch.
pub fn set_mic(on: bool) {
    MIC_OFF.store(!on, std::sync::atomic::Ordering::Relaxed);
}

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

pub fn player_muted(peer: PeerId) -> bool {
    crate::sys::lock(&PLAYER_MUTED).contains(&peer)
}

#[cfg(target_pointer_width = "64")]
pub(crate) fn lock_sdk<'a, L: crate::sys::Lockable + ?Sized>(
    m: &'a L,
    name: &'static str,
) -> crate::sys::lock_order::OrderedGuard<L::Guard<'a>> {
    crate::sys::lock_order::lock_ordered(m, crate::sys::lock_order::LockLevel::SdkState, name)
}

/// Whether any voice room is joined (the overlay shows its voice switches then).
pub fn in_use() -> bool {
    !crate::sys::lock(&S).rooms.is_empty()
}

pub fn devices_allowed() -> bool {
    crate::config::HookConfig::global().net.voice != Some(false) && !quiet_copy()
}

/// A split-screen session's copies share one microphone and one set of speakers: the
/// first player's copy speaks and listens for the PC. The others don't open the devices,
/// send no voice (a game reading the microphone itself would send the same voice again)
/// and play none (it would come out of the same speakers again, and feed back into the
/// microphone); their rooms, data and who's speaking still work.
fn quiet_copy() -> bool {
    crate::window::session_slot().is_some_and(|s| s != 0)
}

/// Whether `peer`'s voice is this PC's own already: another copy in the same
/// split-screen session, in the same room as the player.
fn same_room_here(peer: PeerId) -> bool {
    crate::window::session_slot().is_some() && crate::ipc::on_this_pc(peer)
}

fn send(lan: &Lan, peer: PeerId, room: &str, ch: u8, data: &[u8], reliable: bool) -> SendResult {
    lan.send(peer, &socket(room), ch, data, reliable, reliable, true)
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
    if quiet_copy() {
        log!(
            "voice: split-screen player {}: the PC's microphone and speakers are player 1's; this copy sends and plays no voice",
            crate::window::session_slot().unwrap_or(0) + 1
        );
    }
    devices::update();
}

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

pub fn joined(room: &str) -> bool {
    crate::sys::lock(&S).rooms.contains_key(room)
}

pub fn rooms() -> Vec<String> {
    crate::sys::lock(&S).rooms.keys().cloned().collect()
}

pub fn members(room: &str) -> Vec<PeerId> {
    crate::sys::lock(&S)
        .rooms
        .get(room)
        .map(|r| r.members.iter().copied().collect())
        .unwrap_or_default()
}

fn with_room<T>(room: &str, f: impl FnOnce(&mut Room) -> T) -> Option<T> {
    crate::sys::lock(&S).rooms.get_mut(room).map(f)
}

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
fn scaled(samples: &[i16], gain: f32) -> Vec<i16> {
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
#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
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

/// Left and right gains for a place, -1 (left) to 1 (right): the near side at full
/// volume, the far side down to a quarter (-12 dB) at the extreme, so a voice off to one
/// side is still heard by both ears (a fully one-sided voice is tiring on headphones).
/// The middle plays as a mono voice did.
pub fn pan_gains(pan: f32) -> [f32; 2] {
    let p = if pan.is_finite() {
        pan.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    let far = 1.0 - 0.75 * p.abs();
    if p < 0.0 { [1.0, far] } else { [far, 1.0] }
}

/// A frame as 16 kHz stereo: its first two channels, or a mono frame on both sides.
pub fn to_stereo(f: &Frame) -> Vec<[i16; 2]> {
    let ch = f.channels.max(1) as usize;
    if ch < 2 {
        return to_device(f).into_iter().map(|s| [s, s]).collect();
    }
    let side = |i: usize| Frame {
        rate: f.rate,
        channels: 1,
        samples: f.samples.iter().skip(i).step_by(ch).copied().collect(),
    };
    let (l, r) = (
        resample(&side(0), DEVICE_RATE),
        resample(&side(1), DEVICE_RATE),
    );
    l.into_iter().zip(r).map(|(l, r)| [l, r]).collect()
}

fn encode_audio(f: &Frame) -> Vec<u8> {
    let mut out = Vec::with_capacity(6 + f.samples.len() * 2);
    out.push(AUDIO);
    out.extend_from_slice(&f.rate.to_le_bytes());
    out.push(f.channels as u8);
    for s in &f.samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

pub fn decode_audio(b: &[u8]) -> Option<Frame> {
    if b.len() < 6 || b[0] != AUDIO {
        return None;
    }
    let rate = u32::from_le_bytes(b[1..5].try_into().ok()?);
    let channels = b[5] as u32;
    // A rate of 1 made the resampler write 16,000 samples for each one sent.
    if !RATES.contains(&rate) || !(1..=MAX_CHANNELS).contains(&channels) {
        return None;
    }
    let payload = &b[6..];
    let frame_bytes = channels as usize * 2;
    // Empty, truncated, or channel-misaligned PCM frames are dropped.
    if payload.is_empty() || !payload.len().is_multiple_of(frame_bytes) {
        return None;
    }
    // A frame is a few hundredths of a second; one claiming over a second isn't one.
    if payload.len() / 2 > (rate * channels) as usize {
        return None;
    }
    let samples = payload
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| i16::from_le_bytes(c))
        .collect();
    Some(Frame {
        rate,
        channels,
        samples,
    })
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
fn sweep(lan: &Lan) {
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

/// Interleaved samples at any rate and channel count, as 16 kHz mono.
pub fn to_device(f: &Frame) -> Vec<i16> {
    resample(f, DEVICE_RATE)
}

/// Interleaved samples at any rate and channel count, as mono at `rate` (linear).
pub fn resample(f: &Frame, rate: u32) -> Vec<i16> {
    let ch = f.channels.max(1) as usize;
    let mono: Vec<i32> = f
        .samples
        .chunks(ch)
        .map(|c| c.iter().map(|s| *s as i32).sum::<i32>() / c.len() as i32)
        .collect();
    if mono.is_empty() || f.rate == 0 {
        return Vec::new();
    }
    if f.rate == rate {
        return mono.iter().map(|s| *s as i16).collect();
    }
    let n = (mono.len() as u64 * rate as u64 / f.rate as u64) as usize;
    (0..n)
        .map(|i| {
            let pos = i as f64 * f.rate as f64 / rate as f64;
            let a = pos.floor() as usize;
            let b = (a + 1).min(mono.len() - 1);
            let t = pos - a as f64;
            (mono[a.min(mono.len() - 1)] as f64 * (1.0 - t) + mono[b] as f64 * t) as i16
        })
        .collect()
}

/// The microphone's frame, sent to every room PeerParty does the devices for.
fn from_microphone(samples: &[i16]) {
    let Some(lan) = crate::net::lan() else { return };
    let rooms: Vec<String> = crate::sys::lock(&S)
        .rooms
        .iter()
        .filter(|(_, r)| r.device_in && r.sending)
        .map(|(k, _)| k.clone())
        .collect();
    let f = Frame {
        rate: DEVICE_RATE,
        channels: 1,
        samples: samples.to_vec(),
    };
    for room in rooms {
        send_audio(lan, &room, &f);
    }
}

/// Whether a 20 ms frame carries voice: its level against a fixed floor, held open for
/// 300 ms so words aren't clipped.
struct Gate {
    hold: u32,
}

impl Gate {
    fn open(&mut self, samples: &[i16]) -> bool {
        let n = samples.len().max(1) as f64;
        let rms = (samples
            .iter()
            .map(|s| (*s as f64) * (*s as f64))
            .sum::<f64>()
            / n)
            .sqrt();
        if rms > 500.0 {
            self.hold = 15;
        } else if self.hold > 0 {
            self.hold -= 1;
        } else {
            return false;
        }
        true
    }
}

mod devices {
    //! waveIn / waveOut on the chosen devices, each on its own thread.
    use super::*;

    /// Windows `WAVEFORMATEX` (`mmreg.h` under `pshpack1.h`): 18 bytes with no tail padding.
    #[repr(C, packed(2))]
    struct WaveFormatEx {
        format_tag: u16,
        channels: u16,
        samples_per_sec: u32,
        avg_bytes_per_sec: u32,
        block_align: u16,
        bits_per_sample: u16,
        cb_size: u16,
    }

    const _: () = assert!(
        size_of::<WaveFormatEx>() == 18 && std::mem::offset_of!(WaveFormatEx, cb_size) == 16
    );

    #[repr(C)]
    struct WaveHdr {
        data: *mut u8,
        buffer_length: u32,
        bytes_recorded: u32,
        user: usize,
        flags: u32,
        loops: u32,
        next: usize,
        reserved: usize,
    }

    #[link(name = "winmm")]
    unsafe extern "system" {
        fn waveInOpen(
            h: *mut usize,
            dev: u32,
            fmt: *const WaveFormatEx,
            cb: usize,
            inst: usize,
            flags: u32,
        ) -> u32;
        fn waveInPrepareHeader(h: usize, hdr: *mut WaveHdr, size: u32) -> u32;
        fn waveInUnprepareHeader(h: usize, hdr: *mut WaveHdr, size: u32) -> u32;
        fn waveInAddBuffer(h: usize, hdr: *mut WaveHdr, size: u32) -> u32;
        fn waveInStart(h: usize) -> u32;
        fn waveInReset(h: usize) -> u32;
        fn waveInClose(h: usize) -> u32;
        fn waveOutOpen(
            h: *mut usize,
            dev: u32,
            fmt: *const WaveFormatEx,
            cb: usize,
            inst: usize,
            flags: u32,
        ) -> u32;
        fn waveOutPrepareHeader(h: usize, hdr: *mut WaveHdr, size: u32) -> u32;
        fn waveOutUnprepareHeader(h: usize, hdr: *mut WaveHdr, size: u32) -> u32;
        fn waveOutWrite(h: usize, hdr: *mut WaveHdr, size: u32) -> u32;
        fn waveOutReset(h: usize) -> u32;
        fn waveOutClose(h: usize) -> u32;
        fn waveInGetNumDevs() -> u32;
        fn waveInMessage(h: usize, msg: u32, a: usize, b: usize) -> u32;
        fn waveOutMessage(h: usize, msg: u32, a: usize, b: usize) -> u32;
        fn waveOutGetNumDevs() -> u32;
    }

    /// The waveIn / waveOut number of endpoint `id` (DRV_QUERYFUNCTIONINSTANCEID gives
    /// each wave device's endpoint id).
    pub(super) fn wave_index(output: bool, id: &str) -> Option<u32> {
        const QUERY_ID: u32 = 0x0800 + 17;
        const QUERY_ID_SIZE: u32 = 0x0800 + 18;
        let message = |dev: u32, msg: u32, a: usize, b: usize| unsafe {
            if output {
                waveOutMessage(dev as usize, msg, a, b)
            } else {
                waveInMessage(dev as usize, msg, a, b)
            }
        };
        let count = if output {
            output_count()
        } else {
            input_count()
        };
        (0..count).find(|&dev| {
            let mut size = 0u32;
            if message(dev, QUERY_ID_SIZE, &mut size as *mut u32 as usize, 0) != 0
                || !(2..=4096).contains(&size)
            {
                return false;
            }
            // Rounded up: an odd byte count mustn't let the driver write past the end.
            let mut buf = vec![0u16; (size as usize).div_ceil(2)];
            if message(dev, QUERY_ID, buf.as_mut_ptr() as usize, size as usize) != 0 {
                return false;
            }
            let n = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
            String::from_utf16_lossy(&buf[..n]).eq_ignore_ascii_case(id)
        })
    }

    /// The wave device to open for an endpoint (the communications default when Windows
    /// can't say which one it is).
    fn wave_device(output: bool, ep: Option<&Endpoint>) -> u32 {
        ep.and_then(|e| wave_index(output, &e.id))
            .unwrap_or_else(|| communications(output))
    }

    fn label(ep: Option<&Endpoint>) -> String {
        ep.map_or_else(
            || "the communications default".to_string(),
            |e| format!("'{}'", e.name),
        )
    }

    /// The endpoints the devices should be on now: [microphone, speakers].
    fn targets() -> [Option<Endpoint>; 2] {
        [endpoints::effective(false), endpoints::effective(true)]
    }

    /// How often an open device checks whether it should move.
    const RECHECK: Duration = Duration::from_millis(250);

    /// The speakers open now: Some(endpoint id, or None for the communications
    /// default by number), None while closed.
    pub(super) static SPEAKERS_OPEN: Mutex<Option<Option<String>>> =
        Mutex::new("voice.speakers_open", None);

    /// The communications default device (Sound settings), where voice chat belongs and
    /// where the echo canceller listens; the default device if Windows won't say.
    fn communications(output: bool) -> u32 {
        const DRVM_MAPPER_CONSOLEVOICECOM_GET: u32 = 0x2000 + 23;
        let (mut id, mut status) = (WAVE_MAPPER, 0u32);
        let (a, b) = (
            &mut id as *mut u32 as usize,
            &mut status as *mut u32 as usize,
        );
        let r = if output {
            unsafe { waveOutMessage(WAVE_MAPPER as usize, DRVM_MAPPER_CONSOLEVOICECOM_GET, a, b) }
        } else {
            unsafe { waveInMessage(WAVE_MAPPER as usize, DRVM_MAPPER_CONSOLEVOICECOM_GET, a, b) }
        };
        if r == 0 { id } else { WAVE_MAPPER }
    }

    pub(super) fn input_count() -> u32 {
        unsafe { waveInGetNumDevs() }
    }

    pub(super) fn output_count() -> u32 {
        unsafe { waveOutGetNumDevs() }
    }

    const WAVE_MAPPER: u32 = u32::MAX;
    const CALLBACK_EVENT: u32 = 0x0005_0000;
    const WHDR_DONE: u32 = 1;
    const BUFFERS: usize = 4;
    const HDR: u32 = std::mem::size_of::<WaveHdr>() as u32;

    /// Auto-reset Win32 event passed to `waveInOpen`/`waveOutOpen` (`CALLBACK_EVENT`),
    /// automatically closed on drop (always after `waveInClose`/`waveOutClose`).
    struct EventHandle(windows_sys::Win32::Foundation::HANDLE);

    impl EventHandle {
        fn new() -> Option<Self> {
            let h = unsafe {
                windows_sys::Win32::System::Threading::CreateEventW(
                    std::ptr::null(),
                    0,
                    0,
                    std::ptr::null(),
                )
            };
            (!h.is_null()).then_some(Self(h))
        }

        fn raw(&self) -> usize {
            self.0 as usize
        }

        fn wait(&self, timeout: Duration) {
            let ms = timeout.as_millis().min(u32::MAX as u128) as u32;
            unsafe {
                windows_sys::Win32::System::Threading::WaitForSingleObject(self.0, ms);
            }
        }
    }

    impl Drop for EventHandle {
        fn drop(&mut self) {
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.0);
            }
        }
    }

    /// 16 kHz 16-bit PCM: mono for the microphone, stereo for the speakers.
    fn format(channels: u16) -> WaveFormatEx {
        WaveFormatEx {
            format_tag: 1, // WAVE_FORMAT_PCM
            channels,
            samples_per_sec: DEVICE_RATE,
            avg_bytes_per_sec: DEVICE_RATE * 2 * channels as u32,
            block_align: 2 * channels,
            bits_per_sample: 16,
            cb_size: 0,
        }
    }

    static WANT_IN: AtomicBool = AtomicBool::new(false);
    static WANT_OUT: AtomicBool = AtomicBool::new(false);
    static STARTED: std::sync::Once = std::sync::Once::new();
    /// Per (room, speaker) queues of 16 kHz stereo samples waiting to be played.
    static QUEUES: LazyLock<Mutex<HashMap<(String, PeerId), VecDeque<[i16; 2]>>>> =
        LazyLock::new(|| Mutex::new("voice.queues", Default::default()));
    /// At most this much audio waits per speaker (the rest is late and dropped).
    const MAX_QUEUE: usize = DEVICE_RATE as usize * 3 / 10;

    /// Opens or closes the devices to match what the rooms want.
    pub(super) fn update() {
        let (want_in, want_out) = {
            let s = crate::sys::lock(&S);
            (
                s.rooms.values().any(|r| r.device_in && r.sending),
                s.rooms.values().any(|r| r.device_out),
            )
        };
        WANT_IN.store(want_in, Ordering::Relaxed);
        WANT_OUT.store(want_out, Ordering::Relaxed);
        let active = want_in || want_out;
        endpoints::set_active(active);
        if active {
            endpoints::start();
            STARTED.call_once(|| {
                std::thread::spawn(capture_loop);
                std::thread::spawn(playback_loop);
            });
        }
    }

    /// Queues a frame for the speakers at `gain` [left, right].
    pub(super) fn play(room: &str, peer: PeerId, f: &Frame, gain: [f32; 2]) {
        if !WANT_OUT.load(Ordering::Relaxed) {
            return;
        }
        let samples = to_stereo(f);
        let sanitize = |g: f32| if g.is_finite() { g } else { 1.0 };
        let (gl, gr) = (sanitize(gain[0]), sanitize(gain[1]));
        let scale = |s: i16, g: f32| (s as f32 * g).clamp(-32768.0, 32767.0) as i16;
        let mut q = crate::sys::lock(&QUEUES);
        let queue = q.entry((room.to_string(), peer)).or_default();
        queue.extend(samples.iter().map(|[l, r]| [scale(*l, gl), scale(*r, gr)]));
        while queue.len() > MAX_QUEUE {
            queue.pop_front();
        }
    }

    pub(super) fn drop_room(room: &str) {
        crate::sys::lock(&QUEUES).retain(|(r, _), _| r != room);
    }

    pub(super) fn drop_peer(peer: PeerId) {
        crate::sys::lock(&QUEUES).retain(|(_, p), _| *p != peer);
    }

    pub(super) fn drop_room_peer(room: &str, peer: PeerId) {
        crate::sys::lock(&QUEUES).remove(&(room.to_string(), peer));
    }

    #[cfg(test)]
    pub(super) fn seed_queue_for_test(room: &str, peer: PeerId) {
        crate::sys::lock(&QUEUES)
            .entry((room.to_string(), peer))
            .or_default()
            .push_back([100, 100]);
    }

    #[cfg(test)]
    pub(super) fn has_queued_for_test(room: &str, peer: PeerId) -> bool {
        crate::sys::lock(&QUEUES).contains_key(&(room.to_string(), peer))
    }

    /// One frame of everyone's voices, added together (interleaved stereo) into `dst`.
    fn mix_into(dst: &mut [i16; FRAME * 2]) {
        let mut acc = [0i32; FRAME * 2];
        let mut q = crate::sys::lock(&QUEUES);
        for queue in q.values_mut() {
            for o in acc.as_chunks_mut::<2>().0 {
                match queue.pop_front() {
                    Some([l, r]) => {
                        o[0] += l as i32;
                        o[1] += r as i32;
                    }
                    None => break,
                }
            }
        }
        q.retain(|_, v| !v.is_empty());
        for (d, s) in dst.iter_mut().zip(acc.iter()) {
            *d = (*s).clamp(-32768, 32767) as i16;
        }
    }

    struct Buffers {
        hdrs: Box<[WaveHdr; BUFFERS]>,
        _data: Vec<Vec<i16>>,
    }

    /// Buffers of `samples` 16-bit samples each.
    fn buffers(samples: usize) -> Buffers {
        let mut data: Vec<Vec<i16>> = (0..BUFFERS).map(|_| vec![0i16; samples]).collect();
        let hdrs = Box::new(std::array::from_fn(|i| WaveHdr {
            data: data[i].as_mut_ptr() as *mut u8,
            buffer_length: (samples * 2) as u32,
            bytes_recorded: 0,
            user: 0,
            flags: 0,
            loops: 0,
            next: 0,
            reserved: 0,
        }));
        Buffers { hdrs, _data: data }
    }

    /// Whether to try Windows' echo cancellation first (`PEERPARTY_VOICE_AEC=0` doesn't).
    /// Not under Wine, which has no Voice Capture DSP: waveIn from the start.
    fn aec_wanted() -> bool {
        if crate::sys::wine::is_wine() {
            log!(
                "voice: no Voice Capture DSP{}; the microphone opens without echo cancellation",
                crate::sys::wine::tag()
            );
            return false;
        }
        crate::config::HookConfig::global().net.voice_aec != Some(false)
    }

    /// The microphone through the Voice Capture DSP, while a room wants it and the
    /// devices stay `target`. False if the DSP couldn't start (waveIn takes over).
    fn capture_with_aec(gate: &mut Gate, target: &[Option<Endpoint>; 2]) -> bool {
        let Some(mic) = &target[0] else { return false };
        let Some(mut cap) = aec::Capture::open(&mic.id, target[1].as_ref().map(|e| e.id.as_str()))
        else {
            return false;
        };
        log!(
            "voice: microphone {} open, through Windows' echo cancellation and noise suppression (speakers {} as its reference)",
            label(Some(mic)),
            label(target[1].as_ref())
        );
        let mut pending: Vec<i16> = Vec::with_capacity(FRAME * 4);
        let mut checked = Instant::now();
        while WANT_IN.load(Ordering::Relaxed) {
            if checked.elapsed() >= RECHECK {
                checked = Instant::now();
                if targets() != *target {
                    break;
                }
            }
            if !cap.read(&mut pending) {
                // A DSP that opens but can't read would otherwise be reopened at once,
                // over and over.
                std::thread::sleep(Duration::from_secs(1));
                break;
            }
            let mut at = 0;
            while pending.len() - at >= FRAME {
                let frame = &pending[at..at + FRAME];
                if gate.open(frame) {
                    from_microphone(frame);
                }
                at += FRAME;
            }
            pending.drain(..at);
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(cap);
        log!("voice: microphone closed");
        true
    }

    /// Waits while a room wants the device and the targets stay as they are.
    fn wait_while_unchanged(want: &AtomicBool, target: &[Option<Endpoint>; 2]) {
        while want.load(Ordering::Relaxed) && targets() == *target {
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    /// Whether the waveIn fallback loop should reopen to follow a mic change or retry AEC
    /// after a speaker/mic change.
    pub(super) fn should_reopen_wave_in(
        aec: bool,
        aec_failed_for: Option<&[Option<Endpoint>; 2]>,
        opened_for: &[Option<Endpoint>; 2],
        now: &[Option<Endpoint>; 2],
    ) -> bool {
        now[0] != opened_for[0] || (aec && now[0].is_some() && aec_failed_for != Some(now))
    }

    fn capture_loop() {
        let mut gate = Gate { hold: 0 };
        let aec = aec_wanted();
        let mut aec_failed_for: Option<[Option<Endpoint>; 2]> = None;
        loop {
            if !WANT_IN.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            let target = targets();
            if target[0].is_none() && input_count() == 0 {
                log!("voice: Windows has no microphone; sending nothing until one appears");
                wait_while_unchanged(&WANT_IN, &target);
                continue;
            }
            // Without an endpoint (Windows wouldn't list them) waveIn's default is tried.
            if aec && target[0].is_some() && aec_failed_for.as_ref() != Some(&target) {
                if capture_with_aec(&mut gate, &target) {
                    aec_failed_for = None;
                    continue;
                }
                aec_failed_for = Some(target.clone());
            }
            let ev = EventHandle::new();
            let (cb, cb_flags) = ev.as_ref().map_or((0, 0), |e| (e.raw(), CALLBACK_EVENT));
            let mut h = 0usize;
            let r = unsafe {
                waveInOpen(
                    &mut h,
                    wave_device(false, target[0].as_ref()),
                    &format(1),
                    cb,
                    0,
                    cb_flags,
                )
            };
            if r != 0 {
                log!("voice: no microphone (waveInOpen {r}); sending nothing");
                wait_while_unchanged(&WANT_IN, &target);
                continue;
            }
            log!(
                "voice: microphone {} open (16 kHz mono, no echo cancellation)",
                label(target[0].as_ref())
            );
            let mut b = buffers(FRAME);
            let mut prepared = 0usize;
            let mut setup_err = 0u32;
            for hdr in b.hdrs.iter_mut() {
                let pr = unsafe { waveInPrepareHeader(h, hdr, HDR) };
                if pr != 0 {
                    setup_err = pr;
                    break;
                }
                prepared += 1;
                let ar = unsafe { waveInAddBuffer(h, hdr, HDR) };
                if ar != 0 {
                    setup_err = ar;
                    break;
                }
            }
            if setup_err == 0 {
                setup_err = unsafe { waveInStart(h) };
            }
            if setup_err != 0 {
                log!("voice: microphone failed to start ({setup_err}); sending nothing");
                unsafe {
                    waveInReset(h);
                    for hdr in b.hdrs[..prepared].iter_mut() {
                        waveInUnprepareHeader(h, hdr, HDR);
                    }
                    waveInClose(h);
                }
                wait_while_unchanged(&WANT_IN, &target);
                continue;
            }
            let mut checked = Instant::now();
            let mut failed = false;
            let mut samples = [0i16; FRAME];
            while WANT_IN.load(Ordering::Relaxed) {
                if checked.elapsed() >= RECHECK {
                    checked = Instant::now();
                    let now = targets();
                    if should_reopen_wave_in(aec, aec_failed_for.as_ref(), &target, &now) {
                        break;
                    }
                }
                for hdr in b.hdrs.iter_mut() {
                    let flags = unsafe { std::ptr::read_volatile(&hdr.flags) };
                    if flags & WHDR_DONE != 0 {
                        // Never past the buffer, whatever the driver says it recorded.
                        let recorded = unsafe { std::ptr::read_volatile(&hdr.bytes_recorded) };
                        let n = (recorded.min(hdr.buffer_length) as usize / 2).min(FRAME);
                        unsafe {
                            std::ptr::copy_nonoverlapping(
                                hdr.data as *const i16,
                                samples.as_mut_ptr(),
                                n,
                            );
                        }
                        let ar = unsafe { waveInAddBuffer(h, hdr, HDR) };
                        if ar != 0 {
                            log!("voice: microphone read stopped (waveInAddBuffer {ar})");
                            failed = true;
                            break;
                        }
                        if n > 0 && gate.open(&samples[..n]) {
                            from_microphone(&samples[..n]);
                        }
                    }
                }
                if failed {
                    break;
                }
                if let Some(ev) = &ev {
                    ev.wait(RECHECK);
                } else {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            unsafe {
                waveInReset(h);
                for hdr in b.hdrs.iter_mut() {
                    waveInUnprepareHeader(h, hdr, HDR);
                }
                waveInClose(h);
            }
            log!("voice: microphone closed");
            if failed {
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    }

    fn playback_loop() {
        loop {
            if !WANT_OUT.load(Ordering::Relaxed) {
                crate::sys::lock(&QUEUES).clear();
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            let target = targets();
            let ev = EventHandle::new();
            let (cb, cb_flags) = ev.as_ref().map_or((0, 0), |e| (e.raw(), CALLBACK_EVENT));
            let mut h = 0usize;
            let r = unsafe {
                waveOutOpen(
                    &mut h,
                    wave_device(true, target[1].as_ref()),
                    &format(2),
                    cb,
                    0,
                    cb_flags,
                )
            };
            if r != 0 {
                log!("voice: no speakers (waveOutOpen {r}); voices aren't played");
                wait_while_unchanged(&WANT_OUT, &target);
                continue;
            }
            log!(
                "voice: speakers {} open (16 kHz stereo)",
                label(target[1].as_ref())
            );
            *crate::sys::lock(&SPEAKERS_OPEN) = Some(target[1].as_ref().map(|e| e.id.clone()));
            let mut b = buffers(FRAME * 2);
            let mut prepared = 0usize;
            let mut setup_err = 0u32;
            for hdr in b.hdrs.iter_mut() {
                let pr = unsafe { waveOutPrepareHeader(h, hdr, HDR) };
                if pr != 0 {
                    setup_err = pr;
                    break;
                }
                prepared += 1;
                hdr.flags |= WHDR_DONE;
            }
            if setup_err != 0 {
                log!("voice: speakers failed to prepare ({setup_err}); voices aren't played");
                unsafe {
                    waveOutReset(h);
                    for hdr in b.hdrs[..prepared].iter_mut() {
                        waveOutUnprepareHeader(h, hdr, HDR);
                    }
                    waveOutClose(h);
                }
                *crate::sys::lock(&SPEAKERS_OPEN) = None;
                wait_while_unchanged(&WANT_OUT, &target);
                continue;
            }
            let mut checked = Instant::now();
            let mut failed = false;
            let mut frame = [0i16; FRAME * 2];
            while WANT_OUT.load(Ordering::Relaxed) {
                if checked.elapsed() >= RECHECK {
                    checked = Instant::now();
                    if targets()[1] != target[1] {
                        break;
                    }
                }
                for hdr in b.hdrs.iter_mut() {
                    let flags = unsafe { std::ptr::read_volatile(&hdr.flags) };
                    if flags & WHDR_DONE != 0 {
                        mix_into(&mut frame);
                        let wr = unsafe {
                            std::ptr::copy_nonoverlapping(
                                frame.as_ptr(),
                                hdr.data as *mut i16,
                                FRAME * 2,
                            );
                            std::ptr::write_volatile(&mut hdr.flags, flags & !WHDR_DONE);
                            waveOutWrite(h, hdr, HDR)
                        };
                        if wr != 0 {
                            log!("voice: speakers write stopped (waveOutWrite {wr})");
                            failed = true;
                            break;
                        }
                    }
                }
                if failed {
                    break;
                }
                if let Some(ev) = &ev {
                    ev.wait(RECHECK);
                } else {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            unsafe {
                waveOutReset(h);
                for hdr in b.hdrs.iter_mut() {
                    waveOutUnprepareHeader(h, hdr, HDR);
                }
                waveOutClose(h);
            }
            *crate::sys::lock(&SPEAKERS_OPEN) = None;
            if failed {
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A voice frame of a shape Opus takes goes as Opus and comes back as audio of the
    /// same format, much smaller; another shape goes as raw PCM.
    #[test]
    fn voice_goes_as_opus() {
        let (mut a, mut b) = (Opus::default(), Opus::default());
        let speaker = PeerId([1; 16]);
        for (rate, channels, n) in [
            (16_000, 1, 320),
            (48_000, 2, 960),
            (48_000, 1, 480),
            (24_000, 1, 1440),
            (8_000, 1, 160),
        ] {
            let mut total = 0;
            let mut energy = 0f64;
            for k in 0..25 {
                let samples: Vec<i16> = (0..n * channels as usize)
                    .map(|i| {
                        ((((k * n) + i / channels as usize) as f64 * 1300.0 / rate as f64).sin()
                            * 9000.0) as i16
                    })
                    .collect();
                let f = Frame {
                    rate,
                    channels,
                    samples,
                };
                let msg = a.encode(&f).expect("Opus takes it");
                total += msg.len();
                let back = b.decode(speaker, &msg).expect("decodes");
                assert_eq!(
                    (back.rate, back.channels, back.samples.len()),
                    (rate, channels, f.samples.len())
                );
                if k > 5 {
                    energy += back
                        .samples
                        .iter()
                        .map(|s| (*s as f64).powi(2))
                        .sum::<f64>();
                }
            }
            let raw = 25 * (6 + n * channels as usize * 2);
            assert!(
                total * 4 < raw,
                "{rate} Hz x{channels}: {total} bytes, raw {raw}"
            );
            assert!(energy > 0.0, "{rate} Hz x{channels}: silence came back");
        }
        // Not Opus's: an odd rate, an odd length, three channels.
        for f in [
            Frame {
                rate: 44_100,
                channels: 1,
                samples: vec![0; 441],
            },
            Frame {
                rate: 16_000,
                channels: 1,
                samples: vec![0; 300],
            },
            Frame {
                rate: 48_000,
                channels: 3,
                samples: vec![0; 1440],
            },
        ] {
            assert!(a.encode(&f).is_none(), "{f:?}");
        }
    }

    /// What a speaker's Opus messages may claim: a bad header or packet is dropped, and
    /// junk never takes the decoder down.
    #[test]
    fn bad_opus_messages_are_dropped() {
        let mut o = Opus::default();
        let p = PeerId([1; 16]);
        let head = |rate: u32, ch: u8, n: u16| {
            let mut b = vec![OPUS];
            b.extend_from_slice(&rate.to_le_bytes());
            b.push(ch);
            b.extend_from_slice(&n.to_le_bytes());
            b
        };
        for b in [
            head(44_100, 1, 441),
            head(16_000, 3, 320),
            head(16_000, 1, 321),
            head(16_000, 0, 320),
            vec![OPUS, 1, 2],
        ] {
            assert!(o.decode(p, &b).is_none());
        }
        let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
        for _ in 0..3000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let mut b = head(16_000, 1, 320);
            b.extend((0..(x % 200) as usize).map(|i| (x >> (i % 56)) as u8));
            let _ = o.decode(p, &b);
        }
        assert!(o.dec.len() <= 1);
        o.forget(&p);
        assert!(o.dec.is_empty(), "a speaker who left keeps no decoder");
    }

    #[test]
    fn audio_frames_round_trip() {
        let f = Frame {
            rate: 48_000,
            channels: 2,
            samples: vec![1, -2, 300, -32768, 32767, 0],
        };
        assert_eq!(decode_audio(&encode_audio(&f)), Some(f));
        assert_eq!(decode_audio(&[AUDIO, 0, 0, 0, 0, 1]), None);
    }

    /// A frame says its own rate, and playing it means resampling to the device's: at a
    /// rate of 1 each sample sent became 16,000 to compute, on the game's thread.
    #[test]
    fn frames_with_absurd_formats_are_dropped() {
        let frame = |rate: u32, channels: u8, samples: usize| {
            let mut b = vec![AUDIO];
            b.extend_from_slice(&rate.to_le_bytes());
            b.push(channels);
            b.resize(6 + samples * 2, 0);
            b
        };
        assert!(decode_audio(&frame(16_000, 1, 320)).is_some());
        assert!(decode_audio(&frame(48_000, 2, 1920)).is_some());
        for (rate, channels, samples) in [
            (1, 1, 4000),
            (7_999, 1, 320),
            (4_000_000_000, 1, 320),
            (16_000, 9, 320),
            (16_000, 0, 320),
            (16_000, 1, 16_001),
            (16_000, 1, 0),
            (48_000, 2, 3),
        ] {
            assert_eq!(
                decode_audio(&frame(rate, channels, samples)),
                None,
                "{rate} Hz, {channels} channels, {samples} samples"
            );
        }
        // Truncated sample (odd byte count).
        let mut odd = frame(16_000, 1, 1);
        odd.push(0);
        assert_eq!(decode_audio(&odd), None);
    }

    /// A public player isn't in a room for saying so, or for sending audio; they are
    /// once the player here has invited them, and out again when that no longer holds.
    #[test]
    fn a_stranger_is_in_a_room_only_while_vouched_for() {
        use peerparty_core::inet::{self, public};
        use peerparty_core::{Identity, Lobby, Options, Permission, Trust};
        fn quiet(_: &str) {}
        let base = peerparty_core::test_ports::claim(4);
        let port = |n: u16| base + n;
        let start = |name: &str, mine: u16, theirs: u16, disc: u16| {
            let mut c = inet::Config::public(public::PublicCfg::ephemeral(name));
            c.port = mine;
            c.peers = vec![format!("127.0.0.1:{theirs}")];
            (c.dht, c.bootstrap, c.stun, c.node_cache, c.allow_private) =
                (false, Vec::new(), Vec::new(), None, true);
            Lan::start(Options {
                game: format!("test:voice-strangers:{}", std::process::id()),
                identity: Identity::ephemeral(name),
                discovery_port: disc,
                extra_targets: Vec::new(),
                log: quiet,
                internet: None,
                public: Some(c),
                lan_discovery: false,
                public_voice: None,
            })
            .unwrap()
        };
        // `me` is this copy, with voice.rs's rooms; `them` is a stranger driven by hand.
        let (me, them) = (
            start("me", port(0), port(1), port(2)),
            start("them", port(1), port(0), port(3)),
        );
        me.set_public_voice(true);
        them.set_public_voice(true);
        let room = format!("strangers-{}", std::process::id());
        let sock = socket(&room);
        // What `them` got on the room's socket, and one turn of both copies.
        let mut got: Vec<Vec<u8>> = Vec::new();
        let mut turn = |got: &mut Vec<Vec<u8>>| {
            for l in [&me, &them] {
                l.tick();
            }
            for e in me.poll() {
                on_event(&me, &e);
            }
            for e in them.poll() {
                if let Event::ChanRequest { peer, socket } = &e {
                    them.accept(*peer, socket);
                }
            }
            pump(&me);
            while let Some(p) = them.receive_where(None, |s| s == sock) {
                got.push(p.data);
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let wait = |what: &str,
                    got: &mut Vec<Vec<u8>>,
                    turn: &mut dyn FnMut(&mut Vec<Vec<u8>>),
                    done: &dyn Fn(&[Vec<u8>]) -> bool| {
            let until = Instant::now() + Duration::from_secs(30);
            while !done(got) {
                assert!(Instant::now() < until, "timed out waiting for {what}");
                turn(got);
            }
        };
        wait("the two to meet", &mut got, &mut turn, &|_| {
            me.peer_trust(them.me()) == Some(Trust::Public) && them.peer_trust(me.me()).is_some()
        });

        join(&me, &room, false, false);
        // The stranger says it joined, says it's here, and sends audio and data.
        let audio = encode_audio(&Frame {
            rate: 16_000,
            channels: 1,
            samples: vec![9; 320],
        });
        for (ch, msg, reliable) in [
            (CH_CTRL, vec![JOIN], true),
            (CH_CTRL, vec![HERE], true),
            (CH_AUDIO, audio.clone(), false),
            (CH_DATA, vec![DATA, 1], true),
        ] {
            them.send(me.me(), &sock, ch, &msg, reliable, reliable, true);
        }
        for _ in 0..150 {
            turn(&mut got);
        }
        assert!(
            members(&room).is_empty(),
            "a stranger joined a room by saying so"
        );
        assert!(
            got.is_empty(),
            "a stranger was told of, or answered from, a room: {got:?}"
        );
        assert!(take(&room).is_empty());

        // The player here invites them (to a lobby of theirs): now they are told of the
        // room, and their answer makes them a member who is sent its audio.
        let mut l = Lobby::new("test.lobby");
        l.permission = Permission::InviteOnly;
        let lobby = me.create_lobby(l).unwrap();
        me.invite(Some(them.me()), "", Some(&lobby));
        wait("the room to be announced", &mut got, &mut turn, &|g| {
            g.iter().any(|m| m == &[JOIN])
        });
        them.send(me.me(), &sock, CH_CTRL, &[HERE], true, true, true);
        wait("the stranger to be a member", &mut got, &mut turn, &|_| {
            members(&room) == [them.me()]
        });
        got.clear();
        send_audio(
            &me,
            &room,
            &Frame {
                rate: 16_000,
                channels: 1,
                samples: vec![3; 320],
            },
        );
        wait("our audio to reach them", &mut got, &mut turn, &|g| {
            g.iter().any(|m| m.first() == Some(&OPUS))
        });

        // Shown the door (which takes the invite back), they are out of the room too.
        them.join_by_id("test.lobby", &lobby.id).unwrap();
        wait("them to join the lobby", &mut got, &mut turn, &|_| {
            me.lobby(&lobby.id).is_some_and(|l| l.members.len() == 2)
        });
        me.kick(&lobby.id, them.me()).unwrap();
        wait("them to be out of the room", &mut got, &mut turn, &|_| {
            members(&room).is_empty()
        });
        got.clear();
        send_audio(
            &me,
            &room,
            &Frame {
                rate: 16_000,
                channels: 1,
                samples: vec![3; 320],
            },
        );
        them.send(me.me(), &sock, CH_AUDIO, &audio, false, false, true);
        for _ in 0..100 {
            turn(&mut got);
        }
        assert!(
            got.is_empty() && members(&room).is_empty(),
            "audio went to, or came from, someone no longer in the room"
        );
        leave(&me, &room);
        me.shutdown();
        them.shutdown();
    }

    /// Blocking a member stops our audio and data to them as well as theirs to us;
    /// muting only stops theirs.
    #[test]
    fn blocking_works_both_ways() {
        let (a, b) = (PeerId([1; 16]), PeerId([2; 16]));
        let mut r = Room::new(false, false);
        r.members.extend([a, b]);
        assert_eq!(r.audio_to(), [a, b]);
        r.muted.insert(b);
        assert!(!r.hears(b) && r.hears(a));
        assert_eq!(r.audio_to(), [a, b], "muting stops only what we hear");
        r.muted.clear();
        r.blocked.insert(b);
        assert!(!r.hears(b) && r.hears(a));
        assert_eq!(r.audio_to(), [a]);
        assert_eq!(r.data_to(), [a]);
        r.blocked.remove(&b);
        assert_eq!(r.audio_to(), [a, b]);
        assert_eq!(r.data_to(), [a, b]);
        assert!(r.hears(b));
    }

    #[test]
    fn frames_become_16k_mono() {
        // 10 ms of 48 kHz stereo is 160 samples at 16 kHz.
        let f = Frame {
            rate: 48_000,
            channels: 2,
            samples: vec![1000; 960],
        };
        let out = to_device(&f);
        assert_eq!(out.len(), 160);
        assert!(out.iter().all(|s| *s == 1000));
        let same = Frame {
            rate: 16_000,
            channels: 1,
            samples: vec![5, 6, 7],
        };
        assert_eq!(to_device(&same), vec![5, 6, 7]);
        // 40 ms of 16 kHz is 960 samples at 24 kHz (Party's voice format).
        let up = resample(
            &Frame {
                rate: 16_000,
                channels: 1,
                samples: vec![-700; 640],
            },
            24_000,
        );
        assert_eq!(up.len(), 960);
        assert!(up.iter().all(|s| *s == -700));
    }

    #[test]
    fn panning_keeps_the_near_side_full_and_the_far_side_audible() {
        assert_eq!(pan_gains(0.0), [1.0, 1.0]);
        assert_eq!(pan_gains(1.0), [0.25, 1.0]);
        assert_eq!(pan_gains(-1.0), [1.0, 0.25]);
        assert_eq!(pan_gains(5.0), [0.25, 1.0]);
        assert_eq!(pan_gains(f32::NAN), [1.0, 1.0]);
        let [l, r] = pan_gains(0.5);
        assert!((l - 0.625).abs() < 1e-6 && r == 1.0);
    }

    #[test]
    fn frames_play_in_stereo() {
        // Mono goes to both sides; stereo keeps its sides (48 kHz to 16 kHz).
        assert_eq!(
            to_stereo(&Frame {
                rate: 16_000,
                channels: 1,
                samples: vec![7, -7]
            }),
            vec![[7, 7], [-7, -7]]
        );
        let st = to_stereo(&Frame {
            rate: 48_000,
            channels: 2,
            samples: [100, -100].repeat(480),
        });
        assert_eq!(st.len(), 160);
        assert!(st.iter().all(|s| *s == [100, -100]));
    }

    /// The speakers open on the chosen device and move when the choice does; silence
    /// plays (nothing to check on a PC with fewer than two speakers, or with
    /// `PEERPARTY_VOICE=0`).
    #[test]
    fn the_speakers_open_on_the_chosen_device_and_follow_the_choice() {
        let s = snapshot();
        if s.output.list.len() < 2 || !devices_allowed() {
            eprintln!("fewer than two speakers, or devices off: skipped");
            return;
        }
        let before = endpoints::chosen(true);
        let room = format!("speakers-test-{}", std::process::id());
        crate::sys::lock(&S)
            .rooms
            .insert(room.clone(), Room::new(false, true));
        devices::update();
        let open_on = |want: Option<Option<String>>| {
            let until = Instant::now() + Duration::from_secs(10);
            while *crate::sys::lock(&devices::SPEAKERS_OPEN) != want {
                assert!(Instant::now() < until, "speakers didn't come to {want:?}");
                play_local(
                    &Frame {
                        rate: DEVICE_RATE,
                        channels: 2,
                        samples: vec![0; FRAME * 2],
                    },
                    1.0,
                );
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        for e in s.output.list.iter().take(2) {
            choose_device(true, Choice::Device(e.id.clone()));
            open_on(Some(Some(e.id.clone())));
        }
        crate::sys::lock(&S).rooms.remove(&room);
        devices::update();
        open_on(None);
        choose_device(true, before);
    }

    /// Every endpoint Windows lists has its waveIn / waveOut number, so a chosen device
    /// opens (nothing to check on a PC without sound devices).
    #[test]
    fn endpoints_map_to_wave_devices() {
        let s = snapshot();
        for (output, side) in [(false, &s.input), (true, &s.output)] {
            for e in &side.list {
                assert!(
                    devices::wave_index(output, &e.id).is_some(),
                    "no wave device for {e:?}"
                );
            }
        }
    }

    #[test]
    fn nan_volume_falls_back_to_unity_and_events_stay_bounded() {
        let room = format!("nan-vol-{}", std::process::id());
        crate::sys::lock(&S)
            .rooms
            .insert(room.clone(), Room::new(false, false));
        assert!(set_volume(&room, None, f32::NAN));
        assert!(set_volume(&room, Some(PeerId([1; 16])), f32::INFINITY));
        with_room(&room, |r| {
            assert_eq!(r.volume_out, 1.0);
            assert_eq!(r.peer_volume.get(&PeerId([1; 16])), Some(&1.0));
            for _ in 0..EVENTS_MAX + 50 {
                r.push_event(RoomEvent::Joined(PeerId([1; 16])));
            }
            assert_eq!(r.events.len(), EVENTS_MAX);
        });
        crate::sys::lock(&S).rooms.remove(&room);
    }

    #[test]
    fn the_gate_holds_after_speech() {
        let mut g = Gate { hold: 0 };
        assert!(!g.open(&[0; 320]));
        assert!(g.open(&[3000; 320]));
        for _ in 0..15 {
            assert!(g.open(&[0; 320]));
        }
        assert!(!g.open(&[0; 320]));
    }

    #[test]
    fn wave_in_fallback_reopens_to_retry_aec_on_speaker_switch() {
        let ep = |id: &str| Endpoint {
            id: id.into(),
            name: id.into(),
        };
        let initial = [Some(ep("mic-a")), Some(ep("spk-a"))];
        let speaker_changed = [Some(ep("mic-a")), Some(ep("spk-b"))];
        let mic_changed = [Some(ep("mic-b")), Some(ep("spk-a"))];
        let no_mic_a = [None, Some(ep("spk-a"))];
        let no_mic_b = [None, Some(ep("spk-b"))];

        // Unchanged pair stays on waveIn.
        assert!(!devices::should_reopen_wave_in(
            true,
            Some(&initial),
            &initial,
            &initial
        ));
        // Switching speakers while AEC is enabled breaks out to retry AEC.
        assert!(devices::should_reopen_wave_in(
            true,
            Some(&initial),
            &initial,
            &speaker_changed
        ));
        // Switching speakers when AEC is disabled does not interrupt waveIn.
        assert!(!devices::should_reopen_wave_in(
            false,
            None,
            &initial,
            &speaker_changed
        ));
        // Switching microphones always reopens waveIn.
        assert!(devices::should_reopen_wave_in(
            false,
            None,
            &initial,
            &mic_changed
        ));
        assert!(devices::should_reopen_wave_in(
            true,
            Some(&initial),
            &initial,
            &mic_changed
        ));
        // Without a mic endpoint, speaker changes don't reopen waveIn.
        assert!(!devices::should_reopen_wave_in(
            true, None, &no_mic_a, &no_mic_b
        ));
    }

    #[test]
    fn opus_frame_length_and_bitrate_rules() {
        for rate in OPUS_RATES {
            let per_ms = rate as usize / 1000;
            for n in [
                per_ms * 5 / 2,
                per_ms * 5,
                per_ms * 10,
                per_ms * 20,
                per_ms * 40,
                per_ms * 60,
            ] {
                assert_eq!(opus_length(rate, n), Some(n));
                let mono = Frame {
                    rate,
                    channels: 1,
                    samples: vec![0; n],
                };
                assert_eq!(opus_takes(&mono), Some(n));
                let stereo = Frame {
                    rate,
                    channels: 2,
                    samples: vec![0; n * 2],
                };
                assert_eq!(opus_takes(&stereo), Some(n));
            }
            assert_eq!(opus_length(rate, 0), None);
            assert_eq!(opus_length(rate, per_ms * 15), None);
        }
        assert_eq!(opus_length(44_100, 441), None);
        assert_eq!(opus_length(0, 160), None);

        // Invalid channel counts or odd stereo sample counts are rejected.
        assert_eq!(
            opus_takes(&Frame {
                rate: 16_000,
                channels: 0,
                samples: vec![0; 320],
            }),
            None
        );
        assert_eq!(
            opus_takes(&Frame {
                rate: 16_000,
                channels: 3,
                samples: vec![0; 960],
            }),
            None
        );
        assert_eq!(
            opus_takes(&Frame {
                rate: 16_000,
                channels: 2,
                samples: vec![0; 639],
            }),
            None
        );

        assert_eq!(opus_bitrate(8_000, 1), 16_000);
        assert_eq!(opus_bitrate(16_000, 1), 24_000);
        assert_eq!(opus_bitrate(48_000, 1), 32_000);
        assert_eq!(opus_bitrate(48_000, 2), 48_000);
    }

    #[test]
    fn decode_audio_validates_headers_alignment_and_bounds() {
        let f = Frame {
            rate: 16_000,
            channels: 2,
            samples: vec![100, -100, 32_000, -32_000],
        };
        let wire = encode_audio(&f);
        assert_eq!(decode_audio(&wire), Some(f));

        // Short buffer or wrong tag.
        assert_eq!(decode_audio(&[]), None);
        assert_eq!(decode_audio(&[AUDIO, 0, 0, 0, 0]), None);
        let mut wrong_tag = wire.clone();
        wrong_tag[0] = OPUS;
        assert_eq!(decode_audio(&wrong_tag), None);

        // Rate outside 8_000..=96_000.
        for bad_rate in [0u32, 1, 7_999, 96_001] {
            let mut b = wire.clone();
            b[1..5].copy_from_slice(&bad_rate.to_le_bytes());
            assert_eq!(decode_audio(&b), None);
        }

        // Invalid channel counts.
        for bad_ch in [0u8, 9, 255] {
            let mut b = wire.clone();
            b[5] = bad_ch;
            assert_eq!(decode_audio(&b), None);
        }

        // Empty payload and channel-misaligned payload.
        assert_eq!(decode_audio(&wire[..6]), None);
        assert_eq!(decode_audio(&wire[..8]), None);
        assert_eq!(decode_audio(&wire[..7]), None);

        // Over-1-second payload is rejected.
        let mut huge = vec![0u8; 6 + (8_000 + 1) * 2];
        huge[0] = AUDIO;
        huge[1..5].copy_from_slice(&8_000u32.to_le_bytes());
        huge[5] = 1;
        assert_eq!(decode_audio(&huge), None);
    }

    #[test]
    fn opus_decode_rejects_invalid_headers_and_caps_64_speakers() {
        let mut opus = Opus::default();
        let peer = PeerId([1; 16]);
        assert_eq!(opus.decode(peer, &[]), None);
        assert_eq!(opus.decode(peer, &[OPUS; 8]), None);
        assert_eq!(opus.decode(peer, &[AUDIO; 12]), None);

        // Encode a real 20ms 16 kHz mono frame.
        let frame = Frame {
            rate: 16_000,
            channels: 1,
            samples: vec![500; 320],
        };
        let pkt = opus.encode(&frame).expect("encode valid opus frame");

        // Corrupt channels or frame sample count in header.
        let mut bad_ch = pkt.clone();
        bad_ch[5] = 3;
        assert_eq!(opus.decode(peer, &bad_ch), None);
        let mut bad_n = pkt.clone();
        bad_n[6..8].copy_from_slice(&123u16.to_le_bytes());
        assert_eq!(opus.decode(peer, &bad_n), None);

        // Fill all 64 speaker decoder slots; the 65th is dropped until one is forgotten.
        for i in 0u8..64 {
            let p = PeerId([i; 16]);
            assert!(opus.decode(p, &pkt).is_some(), "slot {i} should decode");
        }
        let extra = PeerId([200; 16]);
        assert!(opus.decode(extra, &pkt).is_none());
        opus.forget(&PeerId([0; 16]));
        assert!(opus.decode(extra, &pkt).is_some());
    }

    #[test]
    fn pan_gains_and_to_stereo_handle_extremes_and_non_finite() {
        assert_eq!(pan_gains(0.0), [1.0, 1.0]);
        assert_eq!(pan_gains(-1.0), [1.0, 0.25]);
        assert_eq!(pan_gains(1.0), [0.25, 1.0]);
        assert_eq!(pan_gains(-5.0), [1.0, 0.25]);
        assert_eq!(pan_gains(5.0), [0.25, 1.0]);
        assert_eq!(pan_gains(f32::NAN), [1.0, 1.0]);
        assert_eq!(pan_gains(f32::INFINITY), [1.0, 1.0]);

        let mono = Frame {
            rate: DEVICE_RATE,
            channels: 1,
            samples: vec![100, -200, 300],
        };
        assert_eq!(to_stereo(&mono), vec![[100, 100], [-200, -200], [300, 300]]);

        let stereo = Frame {
            rate: DEVICE_RATE,
            channels: 2,
            samples: vec![10, 20, -30, 40],
        };
        assert_eq!(to_stereo(&stereo), vec![[10, 20], [-30, 40]]);
    }

    #[test]
    fn scaled_clamps_saturation_and_resample_handles_edge_cases() {
        assert_eq!(scaled(&[100, -200, 30_000, -30_000], 0.0), vec![0, 0, 0, 0]);
        assert_eq!(
            scaled(&[100, -200, 30_000, -30_000], 2.0),
            vec![200, -400, i16::MAX, i16::MIN]
        );

        let empty = Frame {
            rate: 16_000,
            channels: 1,
            samples: vec![],
        };
        assert!(resample(&empty, 16_000).is_empty());

        let zero_rate = Frame {
            rate: 0,
            channels: 1,
            samples: vec![10, 20],
        };
        assert!(resample(&zero_rate, 16_000).is_empty());

        // Stereo downmix at same rate averages L and R.
        let stereo = Frame {
            rate: 16_000,
            channels: 2,
            samples: vec![100, 300, -200, 200],
        };
        assert_eq!(resample(&stereo, 16_000), vec![200, 0]);

        // 2x downsample and 2x upsample preserve expected sample counts.
        let f32k = Frame {
            rate: 32_000,
            channels: 1,
            samples: vec![1000; 640],
        };
        let down = resample(&f32k, 16_000);
        assert_eq!(down.len(), 320);
        assert!(down.iter().all(|&s| s == 1000));

        let f8k = Frame {
            rate: 8_000,
            channels: 1,
            samples: vec![500; 160],
        };
        let up = resample(&f8k, 16_000);
        assert_eq!(up.len(), 320);
        assert!(up.iter().all(|&s| s == 500));
    }

    #[test]
    fn room_routing_filters_muting_blocking_and_peer_left() {
        let p1 = PeerId([1; 16]);
        let p2 = PeerId([2; 16]);
        let p3 = PeerId([3; 16]);
        let mut r = Room::new(false, false);
        r.members.insert(p1);
        r.members.insert(p2);
        r.members.insert(p3);

        assert_eq!(r.audio_to(), vec![p1, p2, p3]);
        assert_eq!(r.data_to(), vec![p1, p2, p3]);
        assert!(r.hears(p1));

        // Blocking removes a peer from audio_to, data_to, and hears.
        r.blocked.insert(p2);
        assert_eq!(r.audio_to(), vec![p1, p3]);
        assert_eq!(r.data_to(), vec![p1, p3]);
        assert!(!r.hears(p2));

        // Explicit send_to and hear filters narrow routing further.
        r.send_to = Some(HashSet::from([p1, p2]));
        r.hear = Some(HashSet::from([p1, p3]));
        assert_eq!(r.audio_to(), vec![p1]);
        assert!(r.hears(p1));
        assert!(r.hears(p3));

        // Muting a peer stops hearing them; receiving = false stops hearing everyone.
        r.muted.insert(p1);
        assert!(!r.hears(p1));
        r.receiving = false;
        assert!(!r.hears(p3));

        // peer_left emits Speaking(false) if heard, then Left, and returns false if absent.
        r.heard.insert(p1, Instant::now());
        assert!(r.peer_left(p1));
        assert!(!r.peer_left(p1));
        assert!(matches!(
            r.events.pop_front(),
            Some(RoomEvent::Speaking(p, false)) if p == p1
        ));
        assert!(matches!(
            r.events.pop_front(),
            Some(RoomEvent::Left(p)) if p == p1
        ));
    }

    #[test]
    fn set_sending_volume_and_set_pan_sanitize_non_finite_and_clamp() {
        let room = format!("pan-vol-{}", std::process::id());
        let peer = PeerId([9; 16]);
        crate::sys::lock(&S)
            .rooms
            .insert(room.clone(), Room::new(false, false));

        assert!(set_sending_volume(&room, 0.0));
        with_room(&room, |r| assert_eq!(r.volume_in, 0.0));
        assert!(set_sending_volume(&room, 50.0));
        with_room(&room, |r| assert_eq!(r.volume_in, 1.0));
        assert!(set_sending_volume(&room, 250.0));
        with_room(&room, |r| assert_eq!(r.volume_in, 2.0));
        assert!(set_sending_volume(&room, f32::NAN));
        with_room(&room, |r| assert_eq!(r.volume_in, 1.0));

        assert!(set_pan(&room, peer, -3.5));
        with_room(&room, |r| assert_eq!(r.peer_pan.get(&peer), Some(&-1.0)));
        assert!(set_pan(&room, peer, 4.2));
        with_room(&room, |r| assert_eq!(r.peer_pan.get(&peer), Some(&1.0)));
        assert!(set_pan(&room, peer, f32::INFINITY));
        with_room(&room, |r| assert_eq!(r.peer_pan.get(&peer), Some(&0.0)));

        crate::sys::lock(&S).rooms.remove(&room);
    }

    #[test]
    fn mute_and_block_flush_queued_playback_buffers() {
        let room = format!("flush-test-{}", std::process::id());
        let p1 = PeerId([31; 16]);
        let p2 = PeerId([32; 16]);
        crate::sys::lock(&S)
            .rooms
            .insert(room.clone(), Room::new(false, false));

        // Muting a single peer flushes only that peer's queued audio.
        devices::seed_queue_for_test(&room, p1);
        devices::seed_queue_for_test(&room, p2);
        assert!(set_receiving(&room, Some(p1), false));
        assert!(!devices::has_queued_for_test(&room, p1));
        assert!(devices::has_queued_for_test(&room, p2));

        // Blocking a peer flushes its queued audio.
        assert!(set_blocked(&room, p2, true));
        assert!(!devices::has_queued_for_test(&room, p2));

        // Disabling room receiving flushes all peers in the room.
        devices::seed_queue_for_test(&room, p1);
        devices::seed_queue_for_test(&room, p2);
        assert!(set_receiving(&room, None, false));
        assert!(!devices::has_queued_for_test(&room, p1));
        assert!(!devices::has_queued_for_test(&room, p2));

        // Global overlay mute flushes the peer across rooms.
        devices::seed_queue_for_test(&room, p1);
        set_player_muted(p1, true);
        assert!(!devices::has_queued_for_test(&room, p1));
        set_player_muted(p1, false);

        crate::sys::lock(&S).rooms.remove(&room);
    }
}
