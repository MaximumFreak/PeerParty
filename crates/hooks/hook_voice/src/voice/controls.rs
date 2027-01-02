//! Per-room voice controls, volume/pan adjustments, and audio/data send helpers.

use super::*;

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

/// Scales `samples` by `gain` into `out`, clamping to 16 bits.
pub(super) fn scale_into(samples: &[i16], gain: f32, out: &mut Vec<i16>) {
    out.clear();
    out.extend(samples.iter().map(|&s| {
        (s as f32 * gain)
            .round()
            .clamp(i16::MIN as f32, i16::MAX as f32) as i16
    }));
}

/// Samples scaled by `gain`, held to 16 bits.
#[cfg(test)]
pub(super) fn scaled(samples: &[i16], gain: f32) -> Vec<i16> {
    let mut out = Vec::with_capacity(samples.len());
    scale_into(samples, gain, &mut out);
    out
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

const INLINE_PEERS: usize = 8;

enum AudioTargets {
    Inline([PeerId; INLINE_PEERS], usize),
    Heap(Vec<PeerId>),
}

impl AudioTargets {
    fn collect(peers: impl IntoIterator<Item = PeerId>) -> Self {
        let mut inline = [PeerId([0; 16]); INLINE_PEERS];
        let mut count = 0usize;
        let mut heap: Option<Vec<PeerId>> = None;
        for p in peers {
            if let Some(vec) = heap.as_mut() {
                vec.push(p);
            } else if let Some(slot) = inline.get_mut(count) {
                *slot = p;
                count += 1;
            } else {
                let mut vec = Vec::with_capacity(INLINE_PEERS * 2);
                vec.extend_from_slice(&inline);
                vec.push(p);
                heap = Some(vec);
            }
        }
        match heap {
            Some(vec) => AudioTargets::Heap(vec),
            None => AudioTargets::Inline(inline, count),
        }
    }

    fn is_empty(&self) -> bool {
        match self {
            AudioTargets::Inline(_, n) => *n == 0,
            AudioTargets::Heap(v) => v.is_empty(),
        }
    }

    fn as_slice(&self) -> &[PeerId] {
        match self {
            AudioTargets::Inline(buf, n) => buf.get(..*n).unwrap_or_default(),
            AudioTargets::Heap(v) => v.as_slice(),
        }
    }
}

fn encode_and_emit(
    opus: &mut Opus,
    rate: u32,
    channels: u32,
    samples: &[i16],
    mut emit: impl FnMut(&[u8]),
) {
    if let Some(encoded) = opus.encode_pcm_slice(rate, channels, samples) {
        emit(encoded);
    } else {
        let fallback = encode_audio_pcm(rate, channels, samples);
        emit(&fallback);
    }
}

/// Sends a frame the game (or the microphone) produced to the room. False if not in it.
pub fn send_audio(lan: &Lan, room: &str, frame: &Frame) -> bool {
    send_audio_pcm(lan, room, frame.rate, frame.channels, &frame.samples)
}

/// Slice-taking variant of [`send_audio`] so microphone capture avoids cloning PCM samples.
pub(super) fn send_audio_pcm(
    lan: &Lan,
    room: &str,
    rate: u32,
    channels: u32,
    samples: &[i16],
) -> bool {
    let (members, gain, opus_enc, sock) = {
        let mut s = crate::sys::lock(&S);
        let Some(r) = s.rooms.get_mut(room) else {
            return false;
        };
        if !r.sending || !mic_on() || quiet_copy() {
            return true;
        }
        // The session's other copies are in the room with the player already.
        let members = AudioTargets::collect(
            r.members
                .iter()
                .copied()
                .filter(|&p| r.allows_audio_to(p) && !same_room_here(p)),
        );
        r.last_sent = Some(Instant::now());
        if members.is_empty() {
            return true;
        }
        (
            members,
            r.volume_in,
            std::sync::Arc::clone(&r.opus_enc),
            std::sync::Arc::clone(&r.socket),
        )
    };
    let mut enc = crate::sys::lock(&opus_enc);
    if (gain - 1.0).abs() < f32::EPSILON {
        encode_and_emit(&mut enc.opus, rate, channels, samples, |encoded| {
            for &p in members.as_slice() {
                send_sock(lan, p, &sock, CH_AUDIO, encoded, false);
            }
        });
    } else {
        let mut buf = std::mem::take(&mut enc.scale_buf);
        scale_into(samples, gain, &mut buf);
        encode_and_emit(&mut enc.opus, rate, channels, &buf, |encoded| {
            for &p in members.as_slice() {
                send_sock(lan, p, &sock, CH_AUDIO, encoded, false);
            }
        });
        enc.scale_buf = buf;
    }
    true
}

/// Broadcasts an opaque data payload to peers in `room` when data sending is enabled.
pub fn send_data(lan: &Lan, room: &str, data: &[u8]) -> bool {
    let (members, sock) = {
        let s = crate::sys::lock(&S);
        let Some(r) = s.rooms.get(room) else {
            return false;
        };
        if !r.data_sending {
            return true;
        }
        (r.data_to(), std::sync::Arc::clone(&r.socket))
    };
    if members.is_empty() {
        return true;
    }
    let mut msg = Vec::with_capacity(data.len() + 1);
    msg.push(DATA);
    msg.extend_from_slice(data);
    for p in members {
        send_sock(lan, p, &sock, CH_DATA, &msg, true);
    }
    true
}

/// Room data to chosen players, members yet or not (their room may still be
/// announcing itself). False if we're not in the room.
pub fn send_data_to(lan: &Lan, room: &str, peers: &[PeerId], data: &[u8]) -> bool {
    let Some(targets) = with_room(room, |r| {
        if !r.data_sending || peers.is_empty() {
            return None;
        }
        let targets =
            AudioTargets::collect(peers.iter().copied().filter(|p| !r.blocked.contains(p)));
        if targets.is_empty() {
            None
        } else {
            Some((targets, std::sync::Arc::clone(&r.socket)))
        }
    }) else {
        return false;
    };
    let Some((targets, sock)) = targets else {
        return true;
    };
    let mut msg = Vec::with_capacity(data.len() + 1);
    msg.push(DATA);
    msg.extend_from_slice(data);
    for &p in targets.as_slice() {
        send_sock(lan, p, &sock, CH_DATA, &msg, true);
    }
    true
}

/// Plays audio the game mixed itself (Party's render stream) on the speakers, when a
/// room has them open; stereo stays stereo.
pub fn play_local(f: &Frame, gain: f32) {
    devices::play("", PeerId([0; 16]), f, [gain, gain]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_and_emit_uses_opus_slice_and_pcm_fallback() {
        let mut opus = Opus::default();
        let opus_frame = Frame {
            rate: 48_000,
            channels: 1,
            samples: vec![0i16; 960],
        };
        let mut first_tag = None;
        let mut first_len = 0usize;
        encode_and_emit(
            &mut opus,
            opus_frame.rate,
            opus_frame.channels,
            &opus_frame.samples,
            |bytes| {
                first_tag = bytes.first().copied();
                first_len = bytes.len();
            },
        );
        assert_eq!(first_tag, Some(OPUS));
        assert!(first_len > 8);

        let mut second_tag = None;
        let mut second_len = 0usize;
        encode_and_emit(
            &mut opus,
            opus_frame.rate,
            opus_frame.channels,
            &opus_frame.samples,
            |bytes| {
                second_tag = bytes.first().copied();
                second_len = bytes.len();
            },
        );
        assert_eq!(second_tag, Some(OPUS));
        assert!(second_len > 8);

        let fallback_frame = Frame {
            rate: 44_100,
            channels: 1,
            samples: vec![0i16; 100],
        };
        let mut fb_tag = None;
        encode_and_emit(
            &mut opus,
            fallback_frame.rate,
            fallback_frame.channels,
            &fallback_frame.samples,
            |bytes| {
                fb_tag = bytes.first().copied();
            },
        );
        assert_eq!(fb_tag, Some(AUDIO));
    }
}
