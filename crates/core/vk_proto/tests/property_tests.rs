//! Zero-dependency deterministic property-based tests for `peerparty_vk_proto`.

use peerparty_protocol::frame_ring;
use peerparty_vk_proto::dmabuf::{
    DRM_FORMAT_MOD_LINEAR, DmabufFormatModifiers, DmabufFrame, DmabufHello, DmabufHostCaps,
    DmabufMsg, DmabufPlane, DmabufRelease, DmabufSurface, DmabufSurfaceReject, MAGIC,
    MAX_DIMENSION, MAX_HOST_FORMATS, MAX_MODIFIERS_PER_FORMAT, MAX_MSG_BYTES, MAX_PLANES,
    RAW_VK_FORMATS, VERSION, vk_format_dxgi_and_bpp,
};

const CASES: usize = if cfg!(miri) { 64 } else { 1_500 };

/// Minimal deterministic SplitMix64 PRNG (zero external dependencies).
#[derive(Clone, Copy)]
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn next_u32(&mut self) -> u32 {
        (self.next_u64() >> 32) as u32
    }

    fn next_bool(&mut self) -> bool {
        (self.next_u64() & 1) == 1
    }

    fn range_usize(&mut self, max: usize) -> usize {
        if max == 0 {
            0
        } else {
            (self.next_u64() as usize) % max
        }
    }

    fn gen_bytes(&mut self, max_len: usize) -> Vec<u8> {
        let len = self.range_usize(max_len + 1);
        (0..len).map(|_| self.next_u32() as u8).collect()
    }

    fn gen_dmabuf_msg(&mut self) -> DmabufMsg {
        match self.range_usize(7) {
            0 => DmabufMsg::Hello(DmabufHello {
                pid: self.next_u32(),
                slot: self.next_u32(),
            }),
            1 => {
                let plane_count = (self.range_usize(MAX_PLANES) + 1) as u8;
                let slot_count = (self.range_usize(frame_ring::SLOTS) + 1) as u8;
                let vk_format = RAW_VK_FORMATS[self.range_usize(RAW_VK_FORMATS.len())];
                let (dxgi_format, bpp) = vk_format_dxgi_and_bpp(vk_format).unwrap_or((87, 4));
                let width = (self.next_u32() % MAX_DIMENSION) + 1;
                let drm_modifier = if self.next_bool() {
                    DRM_FORMAT_MOD_LINEAR
                } else {
                    self.next_u64()
                };
                let mut planes = [DmabufPlane::default(); MAX_PLANES];
                for (i, p) in planes[..usize::from(plane_count)].iter_mut().enumerate() {
                    p.offset = self.next_u32();
                    let min_stride = if i == 0 && drm_modifier == DRM_FORMAT_MOD_LINEAR {
                        width.saturating_mul(bpp)
                    } else {
                        1
                    };
                    p.stride = self.next_u32().max(min_stride);
                }
                DmabufMsg::Surface(DmabufSurface {
                    generation: self.next_u32().max(1),
                    width,
                    height: (self.next_u32() % MAX_DIMENSION) + 1,
                    vk_format,
                    dxgi_format,
                    color_space: self.next_u32() % 4,
                    drm_modifier,
                    plane_count,
                    slot_count,
                    planes,
                    y_flip: self.next_bool(),
                })
            }
            2 => DmabufMsg::Frame(DmabufFrame {
                generation: self.next_u32().max(1),
                slot: (self.range_usize(frame_ring::SLOTS)) as u8,
                has_sync_fd: self.next_bool(),
                seq: self.next_u32(),
            }),
            3 => DmabufMsg::Release(DmabufRelease {
                generation: self.next_u32().max(1),
                slot: (self.range_usize(frame_ring::SLOTS)) as u8,
            }),
            4 => {
                let mut device_uuid = [0u8; 16];
                let mut driver_uuid = [0u8; 16];
                device_uuid[..8].copy_from_slice(&self.next_u64().to_le_bytes());
                device_uuid[8..].copy_from_slice(&self.next_u64().to_le_bytes());
                driver_uuid[..8].copy_from_slice(&self.next_u64().to_le_bytes());
                driver_uuid[8..].copy_from_slice(&self.next_u64().to_le_bytes());
                let fmt_count = self.range_usize(MAX_HOST_FORMATS + 1);
                let mut formats = Vec::with_capacity(fmt_count);
                for _ in 0..fmt_count {
                    let mod_count = self.range_usize(8.min(MAX_MODIFIERS_PER_FORMAT + 1));
                    let modifiers = (0..mod_count).map(|_| self.next_u64()).collect();
                    formats.push(DmabufFormatModifiers {
                        vk_format: RAW_VK_FORMATS[self.range_usize(RAW_VK_FORMATS.len())],
                        modifiers,
                    });
                }
                DmabufMsg::HostCaps(DmabufHostCaps {
                    device_uuid,
                    driver_uuid,
                    supports_modifiers: self.next_bool(),
                    formats,
                })
            }
            5 => DmabufMsg::SurfaceReject(DmabufSurfaceReject {
                generation: self.next_u32().max(1),
                force_linear: self.next_bool(),
            }),
            _ => DmabufMsg::PaceRing,
        }
    }
}

#[test]
fn dmabuf_msg_round_trip_truncation_and_trailing_bytes() {
    let seed = 0x7b00_0001_cafe_babe;
    let mut rng = Rng::new(seed);
    for case in 0..CASES {
        let msg = rng.gen_dmabuf_msg();
        let enc = msg.encode();
        assert!(
            enc.len() <= MAX_MSG_BYTES,
            "seed={seed:#x} case={case} len={}",
            enc.len()
        );
        assert_eq!(
            DmabufMsg::decode(&enc).as_ref(),
            Some(&msg),
            "seed={seed:#x} case={case} msg={msg:?}"
        );

        // Truncation of any valid encoding must never panic and must return None.
        let cut = rng.range_usize(enc.len());
        assert_eq!(
            DmabufMsg::decode(&enc[..cut]),
            None,
            "seed={seed:#x} case={case} cut={cut} msg={msg:?}"
        );

        // Trailing bytes must be rejected cleanly.
        let mut extra = enc.clone();
        extra.push(rng.next_u32() as u8);
        assert_eq!(
            DmabufMsg::decode(&extra),
            None,
            "seed={seed:#x} case={case} trailing byte accepted"
        );
    }
}

#[test]
fn dmabuf_decode_never_panics_on_arbitrary_or_header_prefixed_bytes() {
    let seed = 0x7b00_0002_dead_beef;
    let mut rng = Rng::new(seed);
    for case in 0..CASES {
        let junk = rng.gen_bytes(128);
        let _ = DmabufMsg::decode(&junk);

        // Valid magic + version + random tag + random payload exercises every match arm.
        let mut buf = Vec::with_capacity(140);
        buf.extend_from_slice(&MAGIC);
        buf.extend_from_slice(&VERSION.to_le_bytes());
        buf.push((rng.next_u32() % 10) as u8);
        buf.extend_from_slice(&[0u8; 3]);
        buf.extend_from_slice(&rng.gen_bytes(128));
        if let Some(decoded) = DmabufMsg::decode(&buf) {
            let reenc = decoded.encode();
            assert_eq!(
                DmabufMsg::decode(&reenc).as_ref(),
                Some(&decoded),
                "seed={seed:#x} case={case} decoded not re-encodable: {decoded:?}"
            );
        }
    }
}
