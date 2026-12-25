//! Active per-session encoder selector managing hardware H.264/HEVC, MSE fMP4 muxing,
//! and automatic fail-open to `DirtyTileEncoder`.

use crate::config::{ActiveCodec, QualityPreset};
#[cfg(windows)]
use crate::encoder::HwCodec;
#[cfg(windows)]
use crate::encoder::fmp4::Fmp4Muxer;
use crate::encoder::jpeg_tiles::DirtyTileEncoder;
#[cfg(windows)]
use crate::encoder::probe_hardware_encoder_name;
use crate::protocol::{ClientHello, MSG_VIDEO_TILES, VIDEO_FLAG_KEYFRAME};
#[cfg(windows)]
use crate::protocol::{MSG_VIDEO_FMP4, MSG_VIDEO_H264, MSG_VIDEO_HEVC, VIDEO_FLAG_FMP4_INIT};

pub(super) struct SessionEncoder {
    codec: ActiveCodec,
    tiles: DirtyTileEncoder,
    #[cfg(windows)]
    mf: Option<crate::encoder::mf_win::MfHardwareEncoder>,
    #[cfg(windows)]
    mf_dims: (u32, u32),
    #[cfg(windows)]
    mf_codec: HwCodec,
    #[cfg(windows)]
    want_hw: bool,
    #[cfg(windows)]
    fmp4: Option<Fmp4Muxer>,
    #[cfg(windows)]
    fps: u32,
}

impl SessionEncoder {
    pub(super) fn new(
        hello: &ClientHello,
        w: u32,
        h: u32,
        fps: u32,
        preset: QualityPreset,
    ) -> Self {
        let (_, start_q, _) = preset.tile_quality_bounds();
        let tiles = DirtyTileEncoder::new(start_q);

        #[cfg(windows)]
        {
            let (want_hw, mf_codec, codec, fmp4) =
                if hello.webcodecs_hevc && probe_hardware_encoder_name().is_some() {
                    (true, HwCodec::Hevc, ActiveCodec::HevcWebCodecs, None)
                } else if hello.webcodecs_h264 && probe_hardware_encoder_name().is_some() {
                    (true, HwCodec::H264, ActiveCodec::H264WebCodecs, None)
                } else if hello.mse_h264 && probe_hardware_encoder_name().is_some() {
                    (
                        true,
                        HwCodec::H264,
                        ActiveCodec::H264Mse,
                        Some(Fmp4Muxer::new(w as u16, h as u16, fps)),
                    )
                } else {
                    (false, HwCodec::H264, ActiveCodec::DeltaTiles, None)
                };
            Self {
                codec,
                tiles,
                mf: None,
                mf_dims: (0, 0),
                mf_codec,
                want_hw,
                fmp4,
                fps,
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (hello, w, h, fps);
            Self {
                codec: ActiveCodec::DeltaTiles,
                tiles,
            }
        }
    }

    pub(super) fn active_codec(&self) -> ActiveCodec {
        self.codec
    }

    pub(super) fn backend_name(&self) -> &'static str {
        #[cfg(windows)]
        if let Some(mf) = self.mf.as_ref() {
            return mf.backend_name();
        }
        "Adaptive Tiles"
    }

    #[expect(clippy::too_many_arguments, reason = "session frame encode parameters")]
    pub(super) fn encode(
        &mut self,
        pixels: &[u8],
        stride: usize,
        w: u32,
        h: u32,
        is_bgra: bool,
        bitrate_kbps: u32,
        tile_quality: u8,
        force_keyframe: bool,
    ) -> Vec<(u8, u8, Vec<u8>)> {
        #[cfg(windows)]
        if self.want_hw {
            let ew = (w & !1).max(320);
            let eh = (h & !1).max(240);
            if self.mf.is_none() || self.mf_dims != (ew, eh) {
                self.mf = crate::encoder::mf_win::MfHardwareEncoder::new(
                    self.mf_codec,
                    ew,
                    eh,
                    self.fps,
                    bitrate_kbps,
                );
                if self.mf.is_none() && self.mf_codec == HwCodec::Hevc {
                    self.mf_codec = HwCodec::H264;
                    self.codec = ActiveCodec::H264WebCodecs;
                    self.mf = crate::encoder::mf_win::MfHardwareEncoder::new(
                        HwCodec::H264,
                        ew,
                        eh,
                        self.fps,
                        bitrate_kbps,
                    );
                }
                if self.mf.is_some() {
                    self.mf_dims = (ew, eh);
                    if let Some(mux) = self.fmp4.as_mut() {
                        mux.reset(ew as u16, eh as u16, self.fps);
                    }
                } else {
                    self.want_hw = false;
                    self.codec = ActiveCodec::DeltaTiles;
                    self.fmp4 = None;
                }
            }
            if let Some(mf) = self.mf.as_mut() {
                mf.set_bitrate_kbps(bitrate_kbps);
                match mf.encode_rgba(pixels, stride, is_bgra, force_keyframe) {
                    crate::encoder::mf_win::MfEncodeOutcome::Frame(annex_b, is_key) => {
                        let flags = if is_key { VIDEO_FLAG_KEYFRAME } else { 0 };
                        if let Some(mux) = self.fmp4.as_mut() {
                            let (init, frag) = mux.mux_access_unit(&annex_b);
                            let mut pkts = Vec::with_capacity(2);
                            if let Some(init_bytes) = init {
                                pkts.push((
                                    MSG_VIDEO_FMP4,
                                    VIDEO_FLAG_KEYFRAME | VIDEO_FLAG_FMP4_INIT,
                                    init_bytes,
                                ));
                            }
                            if let Some(frag_bytes) = frag {
                                pkts.push((MSG_VIDEO_FMP4, flags, frag_bytes));
                            }
                            return pkts;
                        }
                        let tag = match self.mf_codec {
                            HwCodec::H264 => MSG_VIDEO_H264,
                            HwCodec::Hevc => MSG_VIDEO_HEVC,
                        };
                        return vec![(tag, flags, annex_b)];
                    }
                    crate::encoder::mf_win::MfEncodeOutcome::NeedMoreInput => return Vec::new(),
                    crate::encoder::mf_win::MfEncodeOutcome::Fault => {
                        self.mf = None;
                        self.want_hw = false;
                        self.codec = ActiveCodec::DeltaTiles;
                        self.fmp4 = None;
                        self.tiles.reset_history();
                    }
                }
            }
        }

        let _ = bitrate_kbps;
        self.tiles.set_quality(tile_quality);
        if let Some((payload, full, _count)) = self.tiles.encode_frame(
            pixels,
            stride,
            w as usize,
            h as usize,
            is_bgra,
            force_keyframe,
        ) && !payload.is_empty()
        {
            let flags = if full { VIDEO_FLAG_KEYFRAME } else { 0 };
            return vec![(MSG_VIDEO_TILES, flags, payload)];
        }
        Vec::new()
    }
}
