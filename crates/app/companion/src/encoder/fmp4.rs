//! Zero-latency single-frame Fragmented MP4 (ISO BMFF) muxer for H.264 Annex-B streams.
//!
//! Wraps hardware-encoded H.264 NAL units into a minimal `ftyp+moov` initialization segment
//! plus single-sample `moof+mdat` fragments so plain-HTTP browsers without WebCodecs
//! (where `window.isSecureContext == false`) still decode hardware H.264 via `MediaSource` (MSE).

/// Visits each NAL unit slice in an H.264 Annex-B byte stream (`00 00 01` / `00 00 00 01`)
/// without allocating.
pub fn for_each_annex_b_nal<'a, B>(
    data: &'a [u8],
    mut f: impl FnMut(&'a [u8]) -> std::ops::ControlFlow<B>,
) -> std::ops::ControlFlow<B> {
    let mut i = 0;
    let mut cur_start: Option<usize> = None;
    while i + 3 <= data.len() {
        if cur_start.is_some()
            && let Some(Ok(arr)) = data.get(i..i + 8).map(<[u8; 8]>::try_from)
        {
            let w = u64::from_ne_bytes(arr);
            if (w.wrapping_sub(0x0101_0101_0101_0101) & !w & 0x8080_8080_8080_8080) == 0 {
                i += 8;
                continue;
            }
        }
        let Some(&[b0, b1, b2]) = data.get(i..i + 3) else {
            break;
        };
        if b0 == 0 && b1 == 0 && b2 == 1 {
            let sc_start =
                if i > 0 && data.get(i - 1) == Some(&0) && cur_start.is_none_or(|s| i > s) {
                    i - 1
                } else {
                    i
                };
            if let Some(s) = cur_start
                && sc_start > s
                && let Some(nal) = data.get(s..sc_start)
            {
                let flow = f(nal);
                if flow.is_break() {
                    return flow;
                }
            }
            cur_start = Some(i + 3);
            i += 3;
        } else if b2 > 0 {
            i += 3;
        } else if b1 > 0 {
            i += 2;
        } else {
            i += 1;
        }
    }
    if let Some(s) = cur_start
        && let Some(nal) = data.get(s..).filter(|n| !n.is_empty())
    {
        return f(nal);
    }
    std::ops::ControlFlow::Continue(())
}

/// Extracts individual NAL unit slices from an H.264 Annex-B byte stream (`00 00 01` / `00 00 00 01`).
pub fn split_annex_b_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut nals = Vec::new();
    let _ = for_each_annex_b_nal(data, |nal| {
        nals.push(nal);
        std::ops::ControlFlow::<()>::Continue(())
    });
    nals
}

/// Stateful single-frame fMP4 muxer producing `ftyp+moov` init segments and `moof+mdat` fragments.
pub struct Fmp4Muxer {
    width: u16,
    height: u16,
    timescale: u32,
    sample_duration: u32,
    seq_number: u32,
    decode_time: u64,
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
    init_sent: bool,
}

impl Fmp4Muxer {
    /// Creates a new muxer for `width x height` at `fps` frames per second.
    pub fn new(width: u16, height: u16, fps: u32) -> Self {
        let timescale = 90_000u32;
        let sample_duration = (timescale / fps.clamp(15, 240)).max(1);
        Self {
            width,
            height,
            timescale,
            sample_duration,
            seq_number: 1,
            decode_time: 0,
            sps: None,
            pps: None,
            init_sent: false,
        }
    }

    /// Resets dimensions and forces a fresh `ftyp+moov` init segment on the next IDR.
    pub fn reset(&mut self, width: u16, height: u16, fps: u32) {
        self.width = width;
        self.height = height;
        self.sample_duration = (self.timescale / fps.clamp(15, 240)).max(1);
        self.sps = None;
        self.pps = None;
        self.init_sent = false;
        self.seq_number = 1;
        self.decode_time = 0;
    }

    /// Feeds one H.264 Annex-B access unit. Returns `(optional_init_segment, optional_fragment)`.
    pub fn mux_access_unit(&mut self, annex_b: &[u8]) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
        let mut out = Vec::new();
        let (init_seg, ok) = self.mux_access_unit_into(annex_b, &mut out);
        (init_seg, ok.then_some(out))
    }

    /// Feeds one H.264 Annex-B access unit, writing the `moof+mdat` fragment into `out` so
    /// callers can reuse the allocation across frames. Returns `(optional_init_segment, ok)`.
    pub fn mux_access_unit_into(
        &mut self,
        annex_b: &[u8],
        out: &mut Vec<u8>,
    ) -> (Option<Vec<u8>>, bool) {
        out.clear();
        if annex_b.is_empty() {
            return (None, false);
        }
        let mut is_idr = false;
        let mut sample_len: usize = 0;
        let mut overflow = false;
        out.reserve(FRAG_HEADER_SIZE.saturating_add(annex_b.len()));
        write_media_fragment_header(
            out,
            self.seq_number,
            self.decode_time,
            self.sample_duration,
            false,
            0,
        );
        let flow = for_each_annex_b_nal(annex_b, |nal| {
            let Some(&first) = nal.first() else {
                return std::ops::ControlFlow::Continue(());
            };
            match first & 0x1F {
                7 if self.sps.as_deref() != Some(nal) => {
                    self.sps = Some(nal.to_vec());
                    self.init_sent = false;
                }
                8 if self.pps.as_deref() != Some(nal) => {
                    self.pps = Some(nal.to_vec());
                    self.init_sent = false;
                }
                t @ (1..=6) => {
                    if t == 5 {
                        is_idr = true;
                    }
                    let Some(nal_len) = u32::try_from(nal.len()).ok() else {
                        overflow = true;
                        return std::ops::ControlFlow::Break(());
                    };
                    let Some(next_len) = sample_len
                        .checked_add(4)
                        .and_then(|len| len.checked_add(nal.len()))
                    else {
                        overflow = true;
                        return std::ops::ControlFlow::Break(());
                    };
                    sample_len = next_len;
                    out.extend_from_slice(&nal_len.to_be_bytes());
                    out.extend_from_slice(nal);
                }
                _ => {}
            }
            std::ops::ControlFlow::Continue(())
        });
        let init_seg = if !self.init_sent
            && let (Some(sps), Some(pps)) = (self.sps.as_deref(), self.pps.as_deref())
        {
            match build_init_segment(self.width, self.height, self.timescale, sps, pps) {
                Some(seg) => {
                    self.init_sent = true;
                    Some(seg)
                }
                None => None,
            }
        } else {
            None
        };
        if overflow || flow.is_break() || sample_len == 0 || !self.init_sent {
            out.clear();
            return (init_seg, false);
        }
        if !patch_media_fragment_header(out, is_idr, sample_len) {
            out.clear();
            return (init_seg, false);
        }
        self.seq_number = self.seq_number.wrapping_add(1);
        self.decode_time = self
            .decode_time
            .saturating_add(u64::from(self.sample_duration));
        (init_seg, true)
    }
}

fn mp4_box(fourcc: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let size = (8 + body.len()) as u32;
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(fourcc);
    out.extend_from_slice(body);
    out
}

fn full_box(fourcc: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
    let mut full = Vec::with_capacity(4 + body.len());
    full.push(version);
    full.push(((flags >> 16) & 0xFF) as u8);
    full.push(((flags >> 8) & 0xFF) as u8);
    full.push((flags & 0xFF) as u8);
    full.extend_from_slice(body);
    mp4_box(fourcc, &full)
}

fn concat_boxes(parts: &[Vec<u8>]) -> Vec<u8> {
    let total: usize = parts.iter().map(Vec::len).sum();
    let mut out = Vec::with_capacity(total);
    for p in parts {
        out.extend_from_slice(p);
    }
    out
}

fn build_init_segment(
    width: u16,
    height: u16,
    timescale: u32,
    sps: &[u8],
    pps: &[u8],
) -> Option<Vec<u8>> {
    let ftyp = mp4_box(b"ftyp", b"isom\x00\x00\x02\x00isomiso5avc1mp41");

    // mvhd (version 0)
    let mut mvhd_b = Vec::with_capacity(96);
    mvhd_b.extend_from_slice(&[0u8; 8]); // creation/mod time
    mvhd_b.extend_from_slice(&timescale.to_be_bytes());
    mvhd_b.extend_from_slice(&0u32.to_be_bytes()); // duration = 0 (live)
    mvhd_b.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // rate 1.0
    mvhd_b.extend_from_slice(&0x0100u16.to_be_bytes()); // volume 1.0
    mvhd_b.extend_from_slice(&[0u8; 10]); // reserved
    // Unity matrix
    mvhd_b.extend_from_slice(&[
        0x00, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00, 0x01, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0x40, 0x00, 0, 0,
    ]);
    mvhd_b.extend_from_slice(&[0u8; 24]); // pre_defined
    mvhd_b.extend_from_slice(&2u32.to_be_bytes()); // next_track_ID
    let mvhd = full_box(b"mvhd", 0, 0, &mvhd_b);

    // tkhd (flags=3: enabled + in movie)
    let mut tkhd_b = Vec::with_capacity(80);
    tkhd_b.extend_from_slice(&[0u8; 8]); // creation/mod
    tkhd_b.extend_from_slice(&1u32.to_be_bytes()); // track_ID = 1
    tkhd_b.extend_from_slice(&[0u8; 4]); // reserved
    tkhd_b.extend_from_slice(&0u32.to_be_bytes()); // duration
    tkhd_b.extend_from_slice(&[0u8; 16]); // reserved/layer/group/vol
    tkhd_b.extend_from_slice(&[
        0x00, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00, 0x01, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0x40, 0x00, 0, 0,
    ]);
    tkhd_b.extend_from_slice(&((u32::from(width)) << 16).to_be_bytes());
    tkhd_b.extend_from_slice(&((u32::from(height)) << 16).to_be_bytes());
    let tkhd = full_box(b"tkhd", 0, 0x000003, &tkhd_b);

    // mdhd
    let mut mdhd_b = Vec::with_capacity(20);
    mdhd_b.extend_from_slice(&[0u8; 8]);
    mdhd_b.extend_from_slice(&timescale.to_be_bytes());
    mdhd_b.extend_from_slice(&0u32.to_be_bytes());
    mdhd_b.extend_from_slice(&0x55C4u16.to_be_bytes()); // 'und'
    mdhd_b.extend_from_slice(&0u16.to_be_bytes());
    let mdhd = full_box(b"mdhd", 0, 0, &mdhd_b);

    // hdlr
    let mut hdlr_b = Vec::with_capacity(32);
    hdlr_b.extend_from_slice(&[0u8; 4]);
    hdlr_b.extend_from_slice(b"vide");
    hdlr_b.extend_from_slice(&[0u8; 12]);
    hdlr_b.extend_from_slice(b"VideoHandler\0");
    let hdlr = full_box(b"hdlr", 0, 0, &hdlr_b);

    let vmhd = full_box(b"vmhd", 0, 1, &[0u8; 8]);
    let url = full_box(b"url ", 0, 1, &[]);
    let mut dref_b = Vec::with_capacity(4 + url.len());
    dref_b.extend_from_slice(&1u32.to_be_bytes());
    dref_b.extend_from_slice(&url);
    let dinf = mp4_box(b"dinf", &full_box(b"dref", 0, 0, &dref_b));

    // avcC (ISO/IEC 14496-15 §5.3.3.1.2)
    let profile = sps.get(1).copied().unwrap_or(0x42);
    let compat = sps.get(2).copied().unwrap_or(0xE0);
    let level = sps.get(3).copied().unwrap_or(0x28);
    let sps_len = u16::try_from(sps.len()).ok()?;
    let pps_len = u16::try_from(pps.len()).ok()?;
    let mut avcc_b = Vec::with_capacity(15 + sps.len() + pps.len());
    avcc_b.extend_from_slice(&[1, profile, compat, level, 0xFF, 0xE1]);
    avcc_b.extend_from_slice(&sps_len.to_be_bytes());
    avcc_b.extend_from_slice(sps);
    avcc_b.push(1);
    avcc_b.extend_from_slice(&pps_len.to_be_bytes());
    avcc_b.extend_from_slice(pps);
    // High / High 10 / High 4:2:2 / High 4:4:4 profiles require 4 trailing chroma/bit-depth bytes.
    if matches!(profile, 100 | 110 | 122 | 144) {
        avcc_b.extend_from_slice(&[0xFD, 0xF8, 0xF8, 0x00]);
    }
    let avcc = mp4_box(b"avcC", &avcc_b);

    // avc1 visual sample entry
    let mut avc1_b = Vec::with_capacity(78 + avcc.len());
    avc1_b.extend_from_slice(&[0u8; 6]);
    avc1_b.extend_from_slice(&1u16.to_be_bytes()); // data_ref_index
    avc1_b.extend_from_slice(&[0u8; 16]);
    avc1_b.extend_from_slice(&width.to_be_bytes());
    avc1_b.extend_from_slice(&height.to_be_bytes());
    avc1_b.extend_from_slice(&0x0048_0000u32.to_be_bytes()); // horiz 72 dpi
    avc1_b.extend_from_slice(&0x0048_0000u32.to_be_bytes()); // vert 72 dpi
    avc1_b.extend_from_slice(&0u32.to_be_bytes());
    avc1_b.extend_from_slice(&1u16.to_be_bytes()); // frame_count
    avc1_b.extend_from_slice(&[0u8; 32]); // compressorname
    avc1_b.extend_from_slice(&0x0018u16.to_be_bytes()); // depth 24
    avc1_b.extend_from_slice(&0xFFFFu16.to_be_bytes());
    avc1_b.extend_from_slice(&avcc);
    let avc1 = mp4_box(b"avc1", &avc1_b);

    let mut stsd_b = Vec::with_capacity(4 + avc1.len());
    stsd_b.extend_from_slice(&1u32.to_be_bytes());
    stsd_b.extend_from_slice(&avc1);
    let stsd = full_box(b"stsd", 0, 0, &stsd_b);
    let stts = full_box(b"stts", 0, 0, &0u32.to_be_bytes());
    let stsc = full_box(b"stsc", 0, 0, &0u32.to_be_bytes());
    let stsz = full_box(b"stsz", 0, 0, &[0u8; 8]);
    let stco = full_box(b"stco", 0, 0, &0u32.to_be_bytes());
    let stbl = mp4_box(b"stbl", &concat_boxes(&[stsd, stts, stsc, stsz, stco]));
    let minf = mp4_box(b"minf", &concat_boxes(&[vmhd, dinf, stbl]));
    let mdia = mp4_box(b"mdia", &concat_boxes(&[mdhd, hdlr, minf]));
    let trak = mp4_box(b"trak", &concat_boxes(&[tkhd, mdia]));

    // mvex -> trex
    let mut trex_b = Vec::with_capacity(20);
    trex_b.extend_from_slice(&1u32.to_be_bytes()); // track_ID
    trex_b.extend_from_slice(&1u32.to_be_bytes()); // default_sample_description_index
    trex_b.extend_from_slice(&0u32.to_be_bytes());
    trex_b.extend_from_slice(&0u32.to_be_bytes());
    trex_b.extend_from_slice(&0u32.to_be_bytes());
    let mvex = mp4_box(b"mvex", &full_box(b"trex", 0, 0, &trex_b));

    let moov = mp4_box(b"moov", &concat_boxes(&[mvhd, trak, mvex]));
    Some(concat_boxes(&[ftyp, moov]))
}

const MOOF_SIZE: u32 = 100;
const FRAG_HEADER_SIZE: usize = MOOF_SIZE as usize + 8;

/// Writes the fixed 108-byte `moof+mdat` header into `out`.
///
/// Layout (108-byte fixed header followed by AVCC length-prefixed NAL units):
/// `moof(8) + mfhd(16) + traf(8 + tfhd(20) + tfdt(20) + trun(28)) + mdat_hdr(8)`.
fn write_media_fragment_header(
    out: &mut Vec<u8>,
    seq_number: u32,
    decode_time: u64,
    sample_duration: u32,
    is_idr: bool,
    sample_len_u32: u32,
) {
    let mdat_size = 8u32.saturating_add(sample_len_u32);
    let first_flags: u32 = if is_idr { 0x0200_0000 } else { 0x0101_0000 };

    // moof (100 bytes)
    out.extend_from_slice(&MOOF_SIZE.to_be_bytes());
    out.extend_from_slice(b"moof");
    // mfhd (16 bytes, v0, flags=0)
    out.extend_from_slice(&16u32.to_be_bytes());
    out.extend_from_slice(b"mfhd");
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&seq_number.to_be_bytes());
    // traf (76 bytes)
    out.extend_from_slice(&76u32.to_be_bytes());
    out.extend_from_slice(b"traf");
    // tfhd (20 bytes, v0, flags = default-base-is-moof | default-sample-duration)
    out.extend_from_slice(&20u32.to_be_bytes());
    out.extend_from_slice(b"tfhd");
    out.extend_from_slice(&0x0002_0008u32.to_be_bytes());
    out.extend_from_slice(&1u32.to_be_bytes()); // track_ID
    out.extend_from_slice(&sample_duration.to_be_bytes());
    // tfdt (20 bytes, v1, flags=0)
    out.extend_from_slice(&20u32.to_be_bytes());
    out.extend_from_slice(b"tfdt");
    out.extend_from_slice(&0x0100_0000u32.to_be_bytes());
    out.extend_from_slice(&decode_time.to_be_bytes());
    // trun (28 bytes, v0, flags = data-offset | first-sample-flags | sample-size)
    out.extend_from_slice(&28u32.to_be_bytes());
    out.extend_from_slice(b"trun");
    out.extend_from_slice(&0x0000_0205u32.to_be_bytes());
    out.extend_from_slice(&1u32.to_be_bytes()); // sample_count = 1
    out.extend_from_slice(&(FRAG_HEADER_SIZE as i32).to_be_bytes()); // data_offset = 108
    out.extend_from_slice(&first_flags.to_be_bytes());
    out.extend_from_slice(&sample_len_u32.to_be_bytes());
    // mdat header (8 bytes)
    out.extend_from_slice(&mdat_size.to_be_bytes());
    out.extend_from_slice(b"mdat");
}

fn patch_media_fragment_header(out: &mut [u8], is_idr: bool, sample_len: usize) -> bool {
    let Some(sample_len_u32) = u32::try_from(sample_len).ok() else {
        return false;
    };
    let Some(mdat_size) = 8u32.checked_add(sample_len_u32) else {
        return false;
    };
    let first_flags: u32 = if is_idr { 0x0200_0000 } else { 0x0101_0000 };
    if let Some(dst) = out.get_mut(92..96) {
        dst.copy_from_slice(&first_flags.to_be_bytes());
    } else {
        return false;
    }
    if let Some(dst) = out.get_mut(96..100) {
        dst.copy_from_slice(&sample_len_u32.to_be_bytes());
    } else {
        return false;
    }
    if let Some(dst) = out.get_mut(100..104) {
        dst.copy_from_slice(&mdat_size.to_be_bytes());
    } else {
        return false;
    }
    true
}

#[cfg(test)]
fn build_media_fragment_nals(
    seq_number: u32,
    decode_time: u64,
    sample_duration: u32,
    is_idr: bool,
    vcl_nals: &[&[u8]],
) -> Option<Vec<u8>> {
    if vcl_nals.is_empty() {
        return None;
    }
    let mut sample_len: usize = 0;
    for nal in vcl_nals {
        sample_len = sample_len.checked_add(4)?.checked_add(nal.len())?;
    }
    let sample_len_u32 = u32::try_from(sample_len).ok()?;
    let _ = 8u32.checked_add(sample_len_u32)?;
    let total_len = FRAG_HEADER_SIZE.checked_add(sample_len)?;
    let mut out = Vec::with_capacity(total_len);
    write_media_fragment_header(
        &mut out,
        seq_number,
        decode_time,
        sample_duration,
        is_idr,
        sample_len_u32,
    );
    // AVCC length-prefixed NAL payloads
    for nal in vcl_nals {
        let nal_len = u32::try_from(nal.len()).ok()?;
        out.extend_from_slice(&nal_len.to_be_bytes());
        out.extend_from_slice(nal);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Original byte-by-byte reference scanner for parity verification.
    fn split_annex_b_nals_ref(data: &[u8]) -> Vec<&[u8]> {
        let mut nals = Vec::new();
        let mut i = 0;
        let mut cur_start: Option<usize> = None;
        while i + 2 < data.len() {
            let sc_len = if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
                3
            } else if i + 3 < data.len()
                && data[i] == 0
                && data[i + 1] == 0
                && data[i + 2] == 0
                && data[i + 3] == 1
            {
                4
            } else {
                0
            };
            if sc_len > 0 {
                if let Some(s) = cur_start
                    && i > s
                {
                    nals.push(&data[s..i]);
                }
                cur_start = Some(i + sc_len);
                i += sc_len;
            } else {
                i += 1;
            }
        }
        if let Some(s) = cur_start
            && data.len() > s
        {
            nals.push(&data[s..]);
        }
        nals
    }

    fn assert_parity(data: &[u8]) {
        assert_eq!(
            split_annex_b_nals(data),
            split_annex_b_nals_ref(data),
            "mismatch for input {data:?}"
        );
    }

    #[test]
    fn splits_annex_b_and_emits_init_plus_moof() {
        let mut au = Vec::new();
        au.extend_from_slice(&[0, 0, 0, 1, 0x67, 0x42, 0xE0, 0x28, 0xDA]); // SPS
        au.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xCE, 0x3C, 0x80]); // PPS
        au.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88, 0x84, 0x01, 0x02]); // IDR
        let mut mux = Fmp4Muxer::new(1280, 720, 60);
        let (init, frag) = mux.mux_access_unit(&au);
        let init = init.expect("init segment");
        let frag = frag.expect("media fragment");
        assert_eq!(&init[4..8], b"ftyp");
        assert!(init.windows(4).any(|w| w == b"moov"));
        assert!(init.windows(4).any(|w| w == b"avcC"));
        assert_eq!(&frag[4..8], b"moof");
        assert!(frag.windows(4).any(|w| w == b"mdat"));
    }

    #[test]
    fn split_annex_b_nals_edge_cases_match_reference() {
        let cases: &[&[u8]] = &[
            // Empty, 1-3 byte inputs, no start codes
            &[],
            &[0],
            &[1],
            &[0, 0],
            &[0, 1],
            &[0, 0, 0],
            &[0, 0, 2],
            &[1, 2, 3, 4, 5],
            &[0, 0, 1],
            &[0, 0, 0, 1],
            // Leading garbage before first start code
            &[0xAA, 0xBB, 0xCC, 0, 0, 1, 0x65, 0x01],
            &[0xAA, 0xBB, 0, 0, 0, 1, 0x65, 0x01],
            &[0xAA, 0, 0, 0, 1, 0x65, 0x01],
            // 3-byte and 4-byte start codes mixed
            &[0, 0, 1, 0x67, 0x42, 0, 0, 0, 1, 0x68, 0xCE, 0, 0, 1, 0x65],
            &[0, 0, 0, 1, 0x67, 0, 0, 1, 0x68, 0, 0, 0, 1, 0x65, 0x88],
            // Consecutive / empty NALs
            &[0, 0, 1, 0, 0, 1],
            &[0, 0, 1, 0, 0, 1, 0x65],
            &[0, 0, 0, 1, 0, 0, 0, 1],
            &[0, 0, 0, 1, 0, 0, 0, 1, 0x65],
            &[0, 0, 1, 0, 0, 0, 1, 0x65],
            &[0, 0, 0, 1, 0, 0, 1, 0x65],
            &[0, 0, 1, 1],
            &[0, 0, 0, 1, 1],
            // Runs of 4, 5, 6 zeros before 01
            &[0, 0, 0, 0, 1, 0x65],
            &[0, 0, 0, 0, 0, 1, 0x65],
            &[0, 0, 0, 0, 0, 0, 1, 0x65],
            &[0, 0, 1, 0x67, 0, 0, 0, 0, 1, 0x68],
            &[0, 0, 1, 0x67, 0, 0, 0, 0, 0, 1, 0x68],
            &[0, 0, 1, 0x67, 0, 0, 0, 0, 0, 0, 1, 0x68],
            // Trailing zeros and trailing start code at EOF
            &[0, 0, 1, 0x65, 0],
            &[0, 0, 1, 0x65, 0, 0],
            &[0, 0, 1, 0x65, 0, 0, 0],
            &[0, 0, 1, 0x65, 0, 0, 1],
            &[0, 0, 1, 0x65, 0, 0, 0, 1],
            &[0, 0, 0, 1, 0x65, 0, 0, 0],
            // H.264 00 00 03 escape bytes and near-start-code payloads
            &[0, 0, 1, 0x65, 0, 0, 2, 0xFF, 0, 0, 3, 0x01, 0, 0, 3, 0x00],
            &[0, 0, 1, 0x65, 1, 0, 0, 1, 0x66],
            &[0, 0, 1, 0x65, 0, 1, 0, 0, 1, 0x66],
            &[0, 0, 1, 0x65, 0, 0, 2, 0, 0, 1, 0x66],
            &[0, 0, 1, 0x65, 0, 0, 3, 0, 0, 0, 1, 0x66],
        ];
        for case in cases {
            assert_parity(case);
        }
        assert_eq!(
            split_annex_b_nals(&[0, 0, 1, 0x67, 0x42, 0, 0, 0, 1, 0x68, 0xCE, 0, 0, 1, 0x65]),
            vec![&[0x67u8, 0x42][..], &[0x68u8, 0xCE][..], &[0x65u8][..]]
        );
    }

    #[test]
    fn split_annex_b_nals_exhaustive_ternary_sweep_len_0_to_8() {
        let mut buf = [0u8; 8];
        for len in 0..=8 {
            let total = 3usize.pow(len as u32);
            for mut code in 0..total {
                for slot in &mut buf[..len] {
                    *slot = (code % 3) as u8;
                    code /= 3;
                }
                assert_parity(&buf[..len]);
            }
        }
    }

    fn build_media_fragment_ref(
        seq_number: u32,
        decode_time: u64,
        sample_duration: u32,
        is_idr: bool,
        vcl_nals: &[&[u8]],
    ) -> Vec<u8> {
        let mut sample_data = Vec::new();
        for nal in vcl_nals {
            sample_data.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            sample_data.extend_from_slice(nal);
        }
        let mfhd = full_box(b"mfhd", 0, 0, &seq_number.to_be_bytes());
        let mut tfhd_b = Vec::with_capacity(8);
        tfhd_b.extend_from_slice(&1u32.to_be_bytes());
        tfhd_b.extend_from_slice(&sample_duration.to_be_bytes());
        let tfhd = full_box(b"tfhd", 0, 0x020008, &tfhd_b);
        let tfdt = full_box(b"tfdt", 1, 0, &decode_time.to_be_bytes());
        let first_flags: u32 = if is_idr { 0x0200_0000 } else { 0x0101_0000 };
        let mut trun_b = Vec::with_capacity(16);
        trun_b.extend_from_slice(&1u32.to_be_bytes());
        trun_b.extend_from_slice(&0i32.to_be_bytes());
        trun_b.extend_from_slice(&first_flags.to_be_bytes());
        trun_b.extend_from_slice(&(sample_data.len() as u32).to_be_bytes());
        let trun = full_box(b"trun", 0, 0x000205, &trun_b);
        let traf = mp4_box(b"traf", &concat_boxes(&[tfhd, tfdt, trun]));
        let mut moof = mp4_box(b"moof", &concat_boxes(&[mfhd, traf]));
        let data_offset = (moof.len() + 8) as i32;
        let patch_pos = moof.len() - 12;
        moof[patch_pos..patch_pos + 4].copy_from_slice(&data_offset.to_be_bytes());
        let mdat = mp4_box(b"mdat", &sample_data);
        concat_boxes(&[moof, mdat])
    }

    #[test]
    fn build_media_fragment_nals_matches_reference_byte_for_byte() {
        assert!(build_media_fragment_nals(1, 0, 1500, true, &[]).is_none());

        type FragmentCase<'a> = (u32, u64, u32, bool, &'a [&'a [u8]]);
        let cases: &[FragmentCase<'_>] = &[
            (1, 0, 1500, true, &[&[0x65, 0x88, 0x84, 0x01, 0x02]]),
            (
                2,
                1500,
                1500,
                false,
                &[&[0x41, 0x9A, 0x22, 0x03], &[0x06, 0x05, 0x01, 0x00]],
            ),
            (
                u32::MAX,
                0x0001_0002_0003_0004,
                3000,
                false,
                &[&[0x41; 128], &[0x41; 32], &[0x06, 0xFF]],
            ),
        ];
        for &(seq, dt, dur, is_idr, nals) in cases {
            let expected = build_media_fragment_ref(seq, dt, dur, is_idr, nals);
            let sample_len: usize = nals.iter().map(|n| 4 + n.len()).sum();
            let Some(got) = build_media_fragment_nals(seq, dt, dur, is_idr, nals) else {
                panic!("expected Some fragment for seq={seq}");
            };
            assert_eq!(got, expected);
            assert_eq!(got.len(), 108 + sample_len);
            assert_eq!(got.capacity(), 108 + sample_len);
        }
    }

    #[test]
    fn mux_access_unit_matches_reference_for_mixed_start_codes() {
        let mut idr_au = Vec::new();
        idr_au.extend_from_slice(&[0, 0, 0, 1, 0x67, 0x42, 0xE0, 0x28, 0xDA]); // SPS (4-byte sc)
        idr_au.extend_from_slice(&[0, 0, 1, 0x68, 0xCE, 0x3C, 0x80]); // PPS (3-byte sc)
        idr_au.extend_from_slice(&[0, 0, 1, 0x06, 0x05, 0x01]); // SEI (3-byte sc)
        idr_au.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88, 0x84, 0x01, 0x02]); // IDR (4-byte sc)

        let mut p_au = Vec::new();
        p_au.extend_from_slice(&[0, 0, 1, 0x41, 0x9A, 0x24, 0x6C]); // P-slice (3-byte sc)
        p_au.extend_from_slice(&[0, 0, 0, 1, 0x41, 0x9B, 0x11]); // P-slice (4-byte sc)

        let mut mux = Fmp4Muxer::new(1280, 720, 60);
        let (init, frag_idr) = mux.mux_access_unit(&idr_au);
        assert!(init.is_some());
        let expected_idr = build_media_fragment_ref(
            1,
            0,
            1500,
            true,
            &[&[0x06, 0x05, 0x01], &[0x65, 0x88, 0x84, 0x01, 0x02]],
        );
        assert_eq!(frag_idr.as_deref(), Some(expected_idr.as_slice()));

        let (init_p, frag_p) = mux.mux_access_unit(&p_au);
        assert!(init_p.is_none());
        let expected_p = build_media_fragment_ref(
            2,
            1500,
            1500,
            false,
            &[&[0x41, 0x9A, 0x24, 0x6C], &[0x41, 0x9B, 0x11]],
        );
        assert_eq!(frag_p.as_deref(), Some(expected_p.as_slice()));

        // No VCL NALs -> returns None for fragment.
        let (_, frag_empty) = mux.mux_access_unit(&[0, 0, 0, 1, 0x09, 0xF0]);
        assert!(frag_empty.is_none());
    }

    #[test]
    fn mux_access_unit_into_matches_wrapper_and_reuses_capacity() {
        let mut idr_au = Vec::new();
        idr_au.extend_from_slice(&[0, 0, 0, 1, 0x67, 0x42, 0xE0, 0x28, 0xDA]);
        idr_au.extend_from_slice(&[0, 0, 1, 0x68, 0xCE, 0x3C, 0x80]);
        idr_au.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88, 0x84, 0x01, 0x02]);
        let p_au = [
            0, 0, 1, 0x41, 0x9A, 0x24, 0x6C, 0, 0, 0, 1, 0x41, 0x9B, 0x11,
        ];

        let mut mux_ref = Fmp4Muxer::new(1280, 720, 60);
        let mut mux_reuse = Fmp4Muxer::new(1280, 720, 60);
        let mut out = Vec::with_capacity(4096);
        let initial_cap = out.capacity();
        let initial_ptr = out.as_ptr();

        let (init_ref, frag_ref) = mux_ref.mux_access_unit(&idr_au);
        let (init_got, has_idr) = mux_reuse.mux_access_unit_into(&idr_au, &mut out);
        assert!(has_idr);
        assert_eq!(init_got, init_ref);
        assert_eq!(Some(out.as_slice()), frag_ref.as_deref());
        assert_eq!(out.capacity(), initial_cap);
        assert_eq!(out.as_ptr(), initial_ptr);

        let (init_p_ref, frag_p_ref) = mux_ref.mux_access_unit(&p_au);
        let (init_p_got, has_p) = mux_reuse.mux_access_unit_into(&p_au, &mut out);
        assert!(has_p);
        assert_eq!(init_p_got, init_p_ref);
        assert_eq!(Some(out.as_slice()), frag_p_ref.as_deref());
        assert_eq!(out.capacity(), initial_cap);
        assert_eq!(out.as_ptr(), initial_ptr);

        // Non-VCL AU clears `out` while retaining capacity.
        let (_, has_empty) = mux_reuse.mux_access_unit_into(&[0, 0, 0, 1, 0x09, 0xF0], &mut out);
        assert!(!has_empty);
        assert!(out.is_empty());
        assert_eq!(out.capacity(), initial_cap);
    }

    #[test]
    fn split_annex_b_nals_handles_swar_boundaries_and_straddling_start_codes() {
        let sc3 = [0u8, 0, 1];
        let sc4 = [0u8, 0, 0, 1];
        for sc in [sc3.as_slice(), sc4.as_slice()] {
            for pad_len in 0..=24usize {
                for tail_len in 1..=12usize {
                    let mut stream = Vec::new();
                    let payload_a: Vec<u8> = (0..pad_len).map(|k| ((k % 200) + 1) as u8).collect();
                    let payload_b: Vec<u8> = (0..tail_len).map(|k| ((k % 200) + 2) as u8).collect();
                    stream.extend_from_slice(sc);
                    stream.extend_from_slice(&payload_a);
                    stream.extend_from_slice(sc);
                    stream.extend_from_slice(&payload_b);
                    let nals = split_annex_b_nals(&stream);
                    if payload_a.is_empty() {
                        assert_eq!(nals, vec![payload_b.as_slice()]);
                    } else {
                        assert_eq!(nals, vec![payload_a.as_slice(), payload_b.as_slice()]);
                    }
                }
            }
        }
        // Payload containing embedded zeros and false 00 00 02 sequences must remain intact.
        let body = [0x41, 0x00, 0x00, 0x02, 0x55, 0x66, 0x77, 0x88, 0x99, 0x00];
        let idr = [0x65u8, 0xAA];
        let mut stream = vec![0, 0, 0, 1];
        stream.extend_from_slice(&body);
        stream.extend_from_slice(&[0, 0, 1]);
        stream.extend_from_slice(&idr);
        assert_eq!(
            split_annex_b_nals(&stream),
            vec![body.as_slice(), idr.as_slice()]
        );
    }
}
