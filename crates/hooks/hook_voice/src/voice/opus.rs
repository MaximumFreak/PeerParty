use super::*;

/// A room's Opus state: the encoder for what we send (for one format at a time) and a
/// decoder for each speaker's format, while they're in the room. Boxed: each is large,
/// and the table moves its entries as it grows.
#[derive(Default)]
pub struct Opus {
    enc: Option<((u32, u32), Box<rusty_opus::OpusEncoder>)>,
    pub(super) dec: HashMap<PeerId, ((u32, u32), Box<rusty_opus::OpusDecoder>)>,
}

/// Opus's rates, and a frame's length (samples per channel) when it's one Opus takes:
/// 2.5, 5, 10, 20, 40 or 60 ms.
pub(super) const OPUS_RATES: [u32; 5] = [8_000, 12_000, 16_000, 24_000, 48_000];

pub(super) fn opus_takes(f: &Frame) -> Option<usize> {
    if !(1..=2).contains(&f.channels) || !f.samples.len().is_multiple_of(f.channels as usize) {
        return None;
    }
    opus_length(f.rate, f.samples.len() / f.channels as usize)
}

/// `n` samples a channel, when Opus has a frame that long at `rate`.
pub(super) fn opus_length(rate: u32, n: usize) -> Option<usize> {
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
pub(super) fn opus_bitrate(rate: u32, channels: u32) -> i32 {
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
    pub(super) fn forget(&mut self, peer: &PeerId) {
        self.dec.remove(peer);
    }

    /// A frame as an OPUS message, when Opus takes it.
    pub(super) fn encode(&mut self, f: &Frame) -> Option<Vec<u8>> {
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

pub(super) fn encode_audio(f: &Frame) -> Vec<u8> {
    let mut out = Vec::with_capacity(6 + f.samples.len() * 2);
    out.push(AUDIO);
    out.extend_from_slice(&f.rate.to_le_bytes());
    out.push(f.channels as u8);
    for s in &f.samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// Decodes a raw PCM voice packet into a [`Frame`].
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
#[cfg(windows)]
pub(super) fn from_microphone(samples: &[i16]) {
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
#[cfg(any(windows, test))]
pub(super) struct Gate {
    pub(super) hold: u32,
}

#[cfg(any(windows, test))]
impl Gate {
    pub(super) fn open(&mut self, samples: &[i16]) -> bool {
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
