use super::*;

/// A room's Opus state: the encoder for what we send (for one format at a time) and a
/// decoder for each speaker's format, while they're in the room. Boxed: each is large,
/// and the table moves its entries as it grows.
#[derive(Default)]
pub struct Opus {
    enc: Option<((u32, u32), Box<rusty_opus::OpusEncoder>)>,
    pub(super) dec: HashMap<PeerId, ((u32, u32), Box<rusty_opus::OpusDecoder>)>,
    enc_pcm: Vec<f32>,
    enc_buf: Vec<u8>,
    dec_pcm: Vec<f32>,
}

/// Opus's rates, and a frame's length (samples per channel) when it's one Opus takes:
/// 2.5, 5, 10, 20, 40 or 60 ms.
pub(super) const OPUS_RATES: [u32; 5] = [8_000, 12_000, 16_000, 24_000, 48_000];

pub(super) fn opus_takes_pcm(rate: u32, channels: u32, samples: &[i16]) -> Option<usize> {
    if !(1..=2).contains(&channels) || !samples.len().is_multiple_of(channels as usize) {
        return None;
    }
    opus_length(rate, samples.len() / channels as usize)
}

#[cfg(test)]
pub(super) fn opus_takes(f: &Frame) -> Option<usize> {
    opus_takes_pcm(f.rate, f.channels, &f.samples)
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
    #[cfg(test)]
    pub(super) fn encode(&mut self, f: &Frame) -> Option<Vec<u8>> {
        self.encode_slice(f).map(<[u8]>::to_vec)
    }

    /// Encodes a frame as an OPUS message into `self.enc_buf`, returning a borrowed slice.
    #[cfg(test)]
    pub(super) fn encode_slice(&mut self, f: &Frame) -> Option<&[u8]> {
        self.encode_pcm_slice(f.rate, f.channels, &f.samples)
    }

    /// Encodes raw PCM samples as an OPUS message into `self.enc_buf`, returning a borrowed slice.
    pub(super) fn encode_pcm_slice(
        &mut self,
        rate: u32,
        channels: u32,
        samples: &[i16],
    ) -> Option<&[u8]> {
        let n = opus_takes_pcm(rate, channels, samples)?;
        let shape = (rate, channels);
        if self.enc.as_ref().is_none_or(|(s, _)| *s != shape) {
            let mut e = rusty_opus::OpusEncoder::new(
                rate as i32,
                channels as usize,
                rusty_opus::Application::Voip,
            )
            .ok()?;
            e.bitrate_bps = opus_bitrate(rate, channels);
            self.enc = Some((shape, Box::new(e)));
        }
        let (_, e) = self.enc.as_mut()?;
        if self.enc_buf.is_empty() {
            self.enc_buf.resize(8 + 1275 * 3, 0);
        }
        if let Some(tag) = self.enc_buf.first_mut() {
            *tag = OPUS;
        }
        if let Some(dst) = self.enc_buf.get_mut(1..5) {
            dst.copy_from_slice(&rate.to_le_bytes());
        }
        if let Some(ch) = self.enc_buf.get_mut(5) {
            *ch = channels as u8;
        }
        if let Some(dst) = self.enc_buf.get_mut(6..8) {
            dst.copy_from_slice(&(n as u16).to_le_bytes());
        }
        const INV_I16_SCALE: f32 = 1.0 / 32768.0;
        if self.enc_pcm.len() < samples.len() {
            self.enc_pcm.resize(samples.len(), 0.0);
        }
        let enc_pcm = self.enc_pcm.get_mut(..samples.len())?;
        for (dst, &s) in enc_pcm.iter_mut().zip(samples) {
            *dst = f32::from(s) * INV_I16_SCALE;
        }
        let enc_dst = self.enc_buf.get_mut(8..)?;
        let Ok(len) = e.encode(enc_pcm, n, enc_dst) else {
            self.enc = None;
            return None;
        };
        self.enc_buf.get(..8 + len)
    }

    /// A speaker's OPUS message as a frame. Anything off (a format or length Opus has
    /// no such frame of, no packet at all, a packet that won't decode) is dropped; a
    /// decoder that failed starts over with the next packet.
    pub fn decode(&mut self, from: PeerId, b: &[u8]) -> Option<Frame> {
        // An empty packet would be a lost one to the decoder (it would make one up).
        let (&[tag, r0, r1, r2, r3, ch_u8, n0, n1], payload) = b.split_first_chunk::<8>()?;
        if payload.is_empty() || tag != OPUS {
            return None;
        }
        let rate = u32::from_le_bytes([r0, r1, r2, r3]);
        let channels = ch_u8 as u32;
        let n = u16::from_le_bytes([n0, n1]) as usize;
        // Checked from the header alone: a stranger's 8 bytes don't get a buffer made.
        if !(1..=2).contains(&channels) || opus_length(rate, n).is_none() {
            return None;
        }
        let shape = (rate, channels);
        let dec_len = self.dec.len();
        let d = match self.dec.entry(from) {
            std::collections::hash_map::Entry::Occupied(mut e) => {
                if e.get().0 != shape {
                    let d = rusty_opus::OpusDecoder::new(rate as i32, channels as usize).ok()?;
                    e.insert((shape, Box::new(d)));
                }
                &mut e.into_mut().1
            }
            std::collections::hash_map::Entry::Vacant(e) => {
                if dec_len >= 64 {
                    crate::log_throttled!(1, |n| {
                        crate::log!(
                            "voice: a room already decodes 64 speakers: another one isn't heard ({n} packet(s) so far)"
                        );
                    });
                    return None;
                }
                let d = rusty_opus::OpusDecoder::new(rate as i32, channels as usize).ok()?;
                &mut e.insert((shape, Box::new(d))).1
            }
        };
        let target = n * channels as usize;
        if self.dec_pcm.len() < target {
            self.dec_pcm.resize(target, 0.0);
        }
        let dec_pcm = self.dec_pcm.get_mut(..target)?;
        // A decoder is someone else's code reading a stranger's bytes: if it ever
        // panics on one (it is written not to), that stays with this packet.
        let got = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            d.decode(payload, n, dec_pcm)
        }));
        match got {
            Ok(Ok(got)) if got == n => {
                let samples = dec_pcm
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

#[inline]
fn lerp_q32(a: i16, b: i16, frac: u32) -> i16 {
    let diff = (b as i32 - a as i32) as i64;
    let delta = (diff * frac as i64 + (1i64 << 31)) >> 32;
    let v = (a as i64) + delta;
    v.clamp(i16::MIN as i64, i16::MAX as i64) as i16
}

#[inline]
fn step_q32(src_rate: u32, dst_rate: u32) -> u64 {
    (((src_rate as u64) << 32) + (dst_rate as u64) / 2) / dst_rate as u64
}

fn resample_mono_q32(src: &[i16], src_rate: u32, dst_rate: u32) -> Vec<i16> {
    if src.is_empty() || src_rate == 0 || dst_rate == 0 {
        return Vec::new();
    }
    if src_rate == dst_rate {
        return src.to_vec();
    }
    let n = (src.len() as u64 * dst_rate as u64 / src_rate as u64) as usize;
    if n == 0 {
        return Vec::new();
    }
    let step = step_q32(src_rate, dst_rate);
    let last = src.len() - 1;
    let mut out = Vec::with_capacity(n);
    let mut pos_q32 = 0u64;
    for _ in 0..n {
        let a = ((pos_q32 >> 32) as usize).min(last);
        let b = (a + 1).min(last);
        let frac = pos_q32 as u32;
        let sa = src.get(a).copied().unwrap_or(0);
        let sb = src.get(b).copied().unwrap_or(0);
        out.push(lerp_q32(sa, sb, frac));
        pos_q32 = pos_q32.saturating_add(step);
    }
    out
}

fn resample_to_stereo_with(
    frames: usize,
    rate: u32,
    sample_pair: impl Fn(usize, usize, u32) -> [i16; 2],
    mut emit: impl FnMut([i16; 2]),
) {
    let n = (frames as u64 * DEVICE_RATE as u64 / rate as u64) as usize;
    if n == 0 {
        return;
    }
    let step = step_q32(rate, DEVICE_RATE);
    let last = frames - 1;
    let mut pos_q32 = 0u64;
    for _ in 0..n {
        let a = ((pos_q32 >> 32) as usize).min(last);
        let b = (a + 1).min(last);
        emit(sample_pair(a, b, pos_q32 as u32));
        pos_q32 = pos_q32.saturating_add(step);
    }
}

/// Output length in 16 kHz stereo frames that [`to_stereo_with`] will emit.
pub(super) fn stereo_len(f: &Frame) -> usize {
    if f.rate == 0 || f.samples.is_empty() {
        return 0;
    }
    let ch = f.channels.max(1) as usize;
    let frames = if ch == 1 {
        f.samples.len()
    } else if f.samples.len() < 2 {
        return 0;
    } else {
        (f.samples.len() - 2) / ch + 1
    };
    if f.rate == DEVICE_RATE {
        frames
    } else {
        (frames as u64 * DEVICE_RATE as u64 / f.rate as u64) as usize
    }
}

/// Streams a frame as 16 kHz stereo pairs into `emit` without allocating.
pub(super) fn to_stereo_with(f: &Frame, mut emit: impl FnMut([i16; 2])) {
    if f.rate == 0 || f.samples.is_empty() {
        return;
    }
    let ch = f.channels.max(1) as usize;
    if ch == 1 {
        if f.rate == DEVICE_RATE {
            for &s in &f.samples {
                emit([s, s]);
            }
            return;
        }
        resample_to_stereo_with(
            f.samples.len(),
            f.rate,
            |a, b, frac| {
                let sa = f.samples.get(a).copied().unwrap_or(0);
                let sb = f.samples.get(b).copied().unwrap_or(0);
                let s = lerp_q32(sa, sb, frac);
                [s, s]
            },
            emit,
        );
        return;
    }
    if f.samples.len() < 2 {
        return;
    }
    let frames = (f.samples.len() - 2) / ch + 1;
    if f.rate == DEVICE_RATE {
        if ch == 2 {
            for &[l, r] in f.samples.as_chunks::<2>().0 {
                emit([l, r]);
            }
            return;
        }
        for i in 0..frames {
            let base = i * ch;
            let l = f.samples.get(base).copied().unwrap_or(0);
            let r = f.samples.get(base + 1).copied().unwrap_or(0);
            emit([l, r]);
        }
        return;
    }
    resample_to_stereo_with(
        frames,
        f.rate,
        |a, b, frac| {
            let base_a = a * ch;
            let base_b = b * ch;
            let la = f.samples.get(base_a).copied().unwrap_or(0);
            let lb = f.samples.get(base_b).copied().unwrap_or(0);
            let ra = f.samples.get(base_a + 1).copied().unwrap_or(0);
            let rb = f.samples.get(base_b + 1).copied().unwrap_or(0);
            [lerp_q32(la, lb, frac), lerp_q32(ra, rb, frac)]
        },
        emit,
    );
}

/// A frame as 16 kHz stereo: its first two channels, or a mono frame on both sides.
pub fn to_stereo(f: &Frame) -> Vec<[i16; 2]> {
    let n = stereo_len(f);
    if n == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(n);
    to_stereo_with(f, |pair| out.push(pair));
    out
}

#[cfg(test)]
pub(super) fn encode_audio(f: &Frame) -> Vec<u8> {
    encode_audio_pcm(f.rate, f.channels, &f.samples)
}

pub(super) fn encode_audio_pcm(rate: u32, channels: u32, samples: &[i16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(6 + samples.len() * 2);
    out.push(AUDIO);
    out.extend_from_slice(&rate.to_le_bytes());
    out.push(channels as u8);
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// Decodes a raw PCM voice packet into a [`Frame`].
pub fn decode_audio(b: &[u8]) -> Option<Frame> {
    let (&[tag, r0, r1, r2, r3, ch_u8], payload) = b.split_first_chunk::<6>()?;
    if tag != AUDIO {
        return None;
    }
    let rate = u32::from_le_bytes([r0, r1, r2, r3]);
    let channels = ch_u8 as u32;
    // A rate of 1 made the resampler write 16,000 samples for each one sent.
    if !RATES.contains(&rate) || !(1..=MAX_CHANNELS).contains(&channels) {
        return None;
    }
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
    if f.samples.is_empty() || f.rate == 0 || rate == 0 {
        return Vec::new();
    }
    let ch = f.channels.max(1) as usize;
    if ch == 1 {
        return resample_mono_q32(&f.samples, f.rate, rate);
    }
    let mono: Vec<i16> = if ch == 2 {
        let (pairs, rem) = f.samples.as_chunks::<2>();
        let mut out = Vec::with_capacity(pairs.len() + usize::from(!rem.is_empty()));
        for &[l, r] in pairs {
            out.push(((l as i32 + r as i32) / 2) as i16);
        }
        if let Some(&s) = rem.first() {
            out.push(s);
        }
        out
    } else {
        f.samples
            .chunks(ch)
            .map(|c| (c.iter().map(|s| *s as i32).sum::<i32>() / c.len() as i32) as i16)
            .collect()
    };
    if f.rate == rate {
        return mono;
    }
    resample_mono_q32(&mono, f.rate, rate)
}

/// The microphone's frame, sent to every room PeerParty does the devices for.
#[cfg(windows)]
pub(super) fn from_microphone(samples: &[i16]) {
    let Some(lan) = crate::net::lan() else { return };
    std::thread_local! {
        static MIC_ROOMS: std::cell::RefCell<Vec<String>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }
    MIC_ROOMS.with(|cell| {
        let mut rooms = cell.borrow_mut();
        let mut count = 0usize;
        {
            let s = crate::sys::lock(&S);
            for (k, r) in &s.rooms {
                if r.device_in && r.sending {
                    if let Some(slot) = rooms.get_mut(count) {
                        slot.clone_from(k);
                    } else {
                        rooms.push(k.clone());
                    }
                    count += 1;
                }
            }
        }
        rooms.truncate(count);
        for room in rooms.iter() {
            controls::send_audio_pcm(lan, room, DEVICE_RATE, 1, samples);
        }
    });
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
        let n = samples.len().max(1) as u64;
        let sum_sq = samples.iter().fold(0u64, |acc, &s| {
            let v = s as i64;
            acc.saturating_add((v * v) as u64)
        });
        if sum_sq > 250_000u64.saturating_mul(n) {
            self.hold = 15;
        } else if self.hold > 0 {
            self.hold -= 1;
        } else {
            return false;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resample_f64_ref(f: &Frame, rate: u32) -> Vec<i16> {
        let ch = f.channels.max(1) as usize;
        let mono: Vec<i32> = f
            .samples
            .chunks(ch)
            .map(|c| c.iter().map(|s| *s as i32).sum::<i32>() / c.len() as i32)
            .collect();
        if mono.is_empty() || f.rate == 0 || rate == 0 {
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

    fn to_stereo_f64_ref(f: &Frame) -> Vec<[i16; 2]> {
        let ch = f.channels.max(1) as usize;
        if ch < 2 {
            return resample_f64_ref(f, DEVICE_RATE)
                .into_iter()
                .map(|s| [s, s])
                .collect();
        }
        let side = |i: usize| Frame {
            rate: f.rate,
            channels: 1,
            samples: f.samples.iter().skip(i).step_by(ch).copied().collect(),
        };
        let (l, r) = (
            resample_f64_ref(&side(0), DEVICE_RATE),
            resample_f64_ref(&side(1), DEVICE_RATE),
        );
        l.into_iter().zip(r).map(|(l, r)| [l, r]).collect()
    }

    fn synth_samples(frames: usize, ch: usize) -> Vec<i16> {
        let mut out = Vec::with_capacity(frames * ch);
        for i in 0..frames {
            for c in 0..ch {
                let phase = (i as f64) * 0.13 * (c + 1) as f64 + (c as f64) * 0.7;
                out.push((phase.sin() * 28_000.0) as i16);
            }
        }
        out
    }

    #[test]
    fn to_stereo_and_resample_match_f64_reference_within_one_lsb() {
        // Exact bit-for-bit match at same rate (16 kHz for to_stereo; 48 kHz for resample).
        for ch in [1u32, 2, 6] {
            let f16 = Frame {
                rate: DEVICE_RATE,
                channels: ch,
                samples: synth_samples(320, ch as usize),
            };
            assert_eq!(
                to_stereo(&f16),
                to_stereo_f64_ref(&f16),
                "exact same-rate to_stereo mismatch ch={ch}"
            );

            let f48 = Frame {
                rate: 48_000,
                channels: ch,
                samples: synth_samples(960, ch as usize),
            };
            assert_eq!(
                resample(&f48, 48_000),
                resample_f64_ref(&f48, 48_000),
                "exact same-rate resample mismatch ch={ch}"
            );
        }

        // Resampled to_stereo parity (<= 1 LSB) across rates and channel counts.
        for rate in [8_000u32, 12_000, 24_000, 44_100, 48_000, 96_000] {
            for ch in [0u32, 1, 2, 6] {
                let eff_ch = ch.max(1) as usize;
                let frames = (rate as usize / 50).max(1);
                let f = Frame {
                    rate,
                    channels: ch,
                    samples: synth_samples(frames, eff_ch),
                };
                let got = to_stereo(&f);
                let want = to_stereo_f64_ref(&f);
                assert_eq!(got.len(), want.len(), "to_stereo len rate={rate} ch={ch}");
                for (idx, (g, w)) in got.iter().zip(&want).enumerate() {
                    let dl = (g[0] as i32 - w[0] as i32).abs();
                    let dr = (g[1] as i32 - w[1] as i32).abs();
                    assert!(
                        dl <= 1 && dr <= 1,
                        "to_stereo rate={rate} ch={ch} idx={idx}: got={g:?} want={w:?}"
                    );
                }
            }
        }

        // Resample upsampling (16k -> 48k, 44.1k -> 48k) and downsampling (96k -> 48k).
        for (src_rate, dst_rate) in [(16_000u32, 48_000u32), (44_100, 48_000), (96_000, 48_000)] {
            for ch in [1u32, 2, 6] {
                let f = Frame {
                    rate: src_rate,
                    channels: ch,
                    samples: synth_samples(src_rate as usize / 50, ch as usize),
                };
                let got = resample(&f, dst_rate);
                let want = resample_f64_ref(&f, dst_rate);
                assert_eq!(
                    got.len(),
                    want.len(),
                    "resample len {src_rate}->{dst_rate} ch={ch}"
                );
                for (idx, (g, w)) in got.iter().zip(&want).enumerate() {
                    let diff = (*g as i32 - *w as i32).abs();
                    assert!(
                        diff <= 1,
                        "resample {src_rate}->{dst_rate} ch={ch} idx={idx}: got={g} want={w}"
                    );
                }
            }
        }
    }

    #[test]
    fn to_stereo_and_resample_edge_cases_and_extremes() {
        // Empty PCM and zero sample rate.
        for ch in [0u32, 1, 2, 6] {
            let empty = Frame {
                rate: 48_000,
                channels: ch,
                samples: Vec::new(),
            };
            assert!(to_stereo(&empty).is_empty());
            assert!(resample(&empty, 48_000).is_empty());
            assert!(resample(&empty, 16_000).is_empty());

            let zero_rate = Frame {
                rate: 0,
                channels: ch,
                samples: vec![100; 12],
            };
            assert!(to_stereo(&zero_rate).is_empty());
            assert!(resample(&zero_rate, 16_000).is_empty());
        }
        let valid = Frame {
            rate: 48_000,
            channels: 2,
            samples: vec![100; 12],
        };
        assert!(resample(&valid, 0).is_empty());

        // channels == 0 treated as mono (matches ch.max(1)).
        let ch0 = Frame {
            rate: DEVICE_RATE,
            channels: 0,
            samples: vec![12, -34, 56],
        };
        assert_eq!(to_stereo(&ch0), vec![[12, 12], [-34, -34], [56, 56]]);
        assert_eq!(resample(&ch0, DEVICE_RATE), vec![12, -34, 56]);

        // Single-frame inputs (same rate and resampled).
        for ch in [1u32, 2, 6] {
            let single_same = Frame {
                rate: DEVICE_RATE,
                channels: ch,
                samples: (0..ch as i16).map(|i| (i + 1) * 100).collect(),
            };
            assert_eq!(to_stereo(&single_same), to_stereo_f64_ref(&single_same));
            assert_eq!(
                resample(&single_same, DEVICE_RATE),
                resample_f64_ref(&single_same, DEVICE_RATE)
            );

            let single_up = Frame {
                rate: 8_000,
                channels: ch,
                samples: (0..ch as i16).map(|i| (i + 1) * -150).collect(),
            };
            assert_eq!(to_stereo(&single_up), to_stereo_f64_ref(&single_up));
            assert_eq!(
                resample(&single_up, 48_000),
                resample_f64_ref(&single_up, 48_000)
            );
        }

        // Trailing partial frames (len not a multiple of channels).
        for (ch, samples) in [
            (2u32, vec![100i16]),
            (2, vec![100, -100, 200]),
            (6, vec![10, 20, 30]),
            (6, vec![10, 20, 30, 40, 50, 60, 70]),
            (6, vec![10, 20, 30, 40, 50, 60, 70, 80]),
        ] {
            let f_same = Frame {
                rate: DEVICE_RATE,
                channels: ch,
                samples: samples.clone(),
            };
            assert_eq!(
                to_stereo(&f_same),
                to_stereo_f64_ref(&f_same),
                "partial same-rate to_stereo ch={ch} len={}",
                samples.len()
            );
            assert_eq!(
                resample(&f_same, DEVICE_RATE),
                resample_f64_ref(&f_same, DEVICE_RATE),
                "partial same-rate resample ch={ch} len={}",
                samples.len()
            );

            let f_up = Frame {
                rate: 8_000,
                channels: ch,
                samples,
            };
            assert_eq!(to_stereo(&f_up).len(), to_stereo_f64_ref(&f_up).len());
            assert_eq!(
                resample(&f_up, 48_000).len(),
                resample_f64_ref(&f_up, 48_000).len()
            );
        }

        // Extreme i16::MIN / i16::MAX alternation (no overflow or panic).
        for rate in [8_000u32, 16_000, 44_100, 48_000, 96_000] {
            for ch in [1u32, 2, 6] {
                let samples: Vec<i16> = (0..60 * ch as usize)
                    .map(|i| if i % 2 == 0 { i16::MIN } else { i16::MAX })
                    .collect();
                let f = Frame {
                    rate,
                    channels: ch,
                    samples,
                };
                let st = to_stereo(&f);
                let want_st = to_stereo_f64_ref(&f);
                assert_eq!(st.len(), want_st.len());
                for (g, w) in st.iter().zip(&want_st) {
                    assert!((g[0] as i32 - w[0] as i32).abs() <= 1);
                    assert!((g[1] as i32 - w[1] as i32).abs() <= 1);
                }
                let r = resample(&f, 48_000);
                let want_r = resample_f64_ref(&f, 48_000);
                assert_eq!(r.len(), want_r.len());
                for (g, w) in r.iter().zip(&want_r) {
                    assert!((*g as i32 - *w as i32).abs() <= 1);
                }
            }
        }
    }

    #[test]
    fn resample_stereo_fast_path_matches_exact_including_odd_remainder() {
        let f_even = Frame {
            rate: 48_000,
            channels: 2,
            samples: vec![-32_768, -32_768, 32_767, 32_767, -101, 100, 1, 2],
        };
        assert_eq!(resample(&f_even, 48_000), vec![-32_768, 32_767, 0, 1]);
        let f_odd = Frame {
            rate: 48_000,
            channels: 2,
            samples: vec![100, 200, -300, 100, -777],
        };
        assert_eq!(resample(&f_odd, 48_000), vec![150, -100, -777]);
        assert_eq!(resample(&f_odd, 48_000), resample_f64_ref(&f_odd, 48_000));
    }

    #[test]
    fn gate_open_int_sq_exact_boundary_and_hold() {
        let mut g = Gate { hold: 0 };
        assert!(!g.open(&[]));
        assert!(!g.open(&[500, 500]));
        assert_eq!(g.hold, 0);
        assert!(g.open(&[500, 501]));
        assert_eq!(g.hold, 15);
        for expected in (0..15).rev() {
            assert!(g.open(&[0, 0]));
            assert_eq!(g.hold, expected);
        }
        assert!(!g.open(&[0, 0]));
        assert!(g.open(&[i16::MIN, i16::MIN]));
        assert_eq!(g.hold, 15);
    }
}
