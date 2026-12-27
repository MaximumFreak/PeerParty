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
    client_webcodecs_h264: bool,
    #[cfg(windows)]
    client_mse_h264: bool,
    #[cfg(windows)]
    want_hw: bool,
    #[cfg(windows)]
    fmp4: Option<Fmp4Muxer>,
    #[cfg(windows)]
    fps: u32,
    codec_changed: bool,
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
            let (_, init_kbps, _) = preset.bitrate_bounds_kbps();
            let ew = (w & !1).max(320);
            let eh = (h & !1).max(240);
            let hw_avail = probe_hardware_encoder_name().is_some();
            let (mut want_hw, mut mf_codec, mut codec, mut fmp4) =
                if hello.webcodecs_hevc && hw_avail {
                    (true, HwCodec::Hevc, ActiveCodec::HevcWebCodecs, None)
                } else if hello.webcodecs_h264 && hw_avail {
                    (true, HwCodec::H264, ActiveCodec::H264WebCodecs, None)
                } else if hello.mse_h264
                    && hw_avail
                    && let (Ok(ew16), Ok(eh16)) = (u16::try_from(ew), u16::try_from(eh))
                {
                    (
                        true,
                        HwCodec::H264,
                        ActiveCodec::H264Mse,
                        Some(Fmp4Muxer::new(ew16, eh16, fps)),
                    )
                } else {
                    (false, HwCodec::H264, ActiveCodec::DeltaTiles, None)
                };
            let client_webcodecs_h264 = hello.webcodecs_h264;
            let client_mse_h264 = hello.mse_h264;
            let mut mf = None;
            let mut mf_dims = (0, 0);
            if want_hw {
                mf = crate::encoder::mf_win::MfHardwareEncoder::new(
                    mf_codec, ew, eh, fps, init_kbps,
                );
                if mf.is_none()
                    && mf_codec == HwCodec::Hevc
                    && (client_webcodecs_h264 || client_mse_h264)
                {
                    mf_codec = HwCodec::H264;
                    if client_webcodecs_h264 {
                        codec = ActiveCodec::H264WebCodecs;
                    } else if let (Ok(ew16), Ok(eh16)) = (u16::try_from(ew), u16::try_from(eh)) {
                        codec = ActiveCodec::H264Mse;
                        fmp4 = Some(Fmp4Muxer::new(ew16, eh16, fps));
                    } else {
                        want_hw = false;
                        codec = ActiveCodec::DeltaTiles;
                        fmp4 = None;
                    }
                    if want_hw {
                        mf = crate::encoder::mf_win::MfHardwareEncoder::new(
                            HwCodec::H264,
                            ew,
                            eh,
                            fps,
                            init_kbps,
                        );
                    }
                }
                if mf.is_some() {
                    mf_dims = (ew, eh);
                } else {
                    want_hw = false;
                    codec = ActiveCodec::DeltaTiles;
                    fmp4 = None;
                }
            }
            Self {
                codec,
                tiles,
                mf,
                mf_dims,
                mf_codec,
                client_webcodecs_h264,
                client_mse_h264,
                want_hw,
                fmp4,
                fps,
                codec_changed: false,
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (hello, w, h, fps);
            Self {
                codec: ActiveCodec::DeltaTiles,
                tiles,
                codec_changed: false,
            }
        }
    }

    pub(super) fn active_codec(&self) -> ActiveCodec {
        self.codec
    }

    pub(super) fn take_codec_changed(&mut self) -> bool {
        std::mem::take(&mut self.codec_changed)
    }

    pub(super) fn set_fps(&mut self, fps: u32) {
        #[cfg(windows)]
        {
            let clamped = fps.clamp(30, 144);
            if self.fps != clamped {
                self.fps = clamped;
                // Release the current HW session so the next frame reconfigures GOP/timestamps.
                self.mf = None;
            }
        }
        #[cfg(not(windows))]
        {
            let _ = fps;
        }
    }

    pub(super) fn backend_name(&self) -> &'static str {
        #[cfg(windows)]
        if let Some(mf) = self.mf.as_ref() {
            return mf.backend_name();
        }
        "Adaptive Tiles"
    }

    pub(super) fn encode(
        &mut self,
        frame: &crate::capture::CapturedFrameRef<'_>,
        bitrate_kbps: u32,
        tile_quality: u8,
        force_keyframe: bool,
    ) -> Vec<(u8, u8, Vec<u8>)> {
        let (pixels, stride, w, h, is_bgra) = (
            frame.pixels,
            frame.stride,
            frame.width,
            frame.height,
            frame.is_bgra,
        );
        #[cfg(windows)]
        if self.want_hw && w >= 320 && h >= 240 {
            let ew = w & !1;
            let eh = h & !1;
            if self.mf.is_none() || self.mf_dims != (ew, eh) {
                // Drop any previous hardware encoder session BEFORE activating the new one
                // so GPUs near their concurrent NVENC/AMF session limit never fail resize.
                self.mf = None;
                self.mf = crate::encoder::mf_win::MfHardwareEncoder::new(
                    self.mf_codec,
                    ew,
                    eh,
                    self.fps,
                    bitrate_kbps,
                );
                if self.mf.is_none()
                    && self.mf_codec == HwCodec::Hevc
                    && (self.client_webcodecs_h264 || self.client_mse_h264)
                {
                    self.mf_codec = HwCodec::H264;
                    if self.client_webcodecs_h264 {
                        self.codec = ActiveCodec::H264WebCodecs;
                        self.fmp4 = None;
                    } else if let (Ok(ew16), Ok(eh16)) = (u16::try_from(ew), u16::try_from(eh)) {
                        self.codec = ActiveCodec::H264Mse;
                        self.fmp4 = Some(Fmp4Muxer::new(ew16, eh16, self.fps));
                    } else {
                        self.want_hw = false;
                        self.codec = ActiveCodec::DeltaTiles;
                        self.fmp4 = None;
                        self.codec_changed = true;
                        self.tiles.reset_history();
                    }
                    self.codec_changed = true;
                    if self.want_hw {
                        self.mf = crate::encoder::mf_win::MfHardwareEncoder::new(
                            HwCodec::H264,
                            ew,
                            eh,
                            self.fps,
                            bitrate_kbps,
                        );
                    }
                }
                if self.mf.is_some() {
                    self.mf_dims = (ew, eh);
                    if let Some(mux) = self.fmp4.as_mut() {
                        if let (Ok(ew16), Ok(eh16)) = (u16::try_from(ew), u16::try_from(eh)) {
                            mux.reset(ew16, eh16, self.fps);
                        } else {
                            self.mf = None;
                            self.want_hw = false;
                            self.codec = ActiveCodec::DeltaTiles;
                            self.fmp4 = None;
                            self.codec_changed = true;
                            self.tiles.reset_history();
                        }
                    }
                } else {
                    self.want_hw = false;
                    self.codec = ActiveCodec::DeltaTiles;
                    self.fmp4 = None;
                    self.codec_changed = true;
                }
            }
            if let Some(mf) = self.mf.as_mut() {
                mf.set_bitrate_kbps(bitrate_kbps);
                match mf.encode_rgba(pixels, stride, is_bgra, force_keyframe) {
                    crate::encoder::mf_win::MfEncodeOutcome::Frames(units) => {
                        let mut pkts = Vec::with_capacity(units.len() * 2);
                        for (annex_b, is_key) in units {
                            let flags = if is_key { VIDEO_FLAG_KEYFRAME } else { 0 };
                            if let Some(mux) = self.fmp4.as_mut() {
                                let (init, frag) = mux.mux_access_unit(&annex_b);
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
                            } else {
                                let tag = match self.mf_codec {
                                    HwCodec::H264 => MSG_VIDEO_H264,
                                    HwCodec::Hevc => MSG_VIDEO_HEVC,
                                };
                                pkts.push((tag, flags, annex_b));
                            }
                        }
                        return pkts;
                    }
                    crate::encoder::mf_win::MfEncodeOutcome::NeedMoreInput => return Vec::new(),
                    crate::encoder::mf_win::MfEncodeOutcome::Fault => {
                        self.mf = None;
                        self.want_hw = false;
                        self.codec = ActiveCodec::DeltaTiles;
                        self.fmp4 = None;
                        self.codec_changed = true;
                        self.tiles.reset_history();
                    }
                }
            }
        } else if self.want_hw {
            // Skip transient sub-320x240 splash/minimized frames without permanently
            // disabling the hardware encoder for the rest of the session.
            return Vec::new();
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
