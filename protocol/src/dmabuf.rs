//! Binary wire protocol for zero-copy Linux DMA-BUF frame handoff over a Unix domain
//! socket (`SCM_RIGHTS`) between PeerParty's native Linux Vulkan capture layer and the
//! Linux host compositor.
//!
//! All multi-byte integers are little-endian. Every message begins with a 12-byte header:
//!
//! | offset | size | field |
//! |---|---|---|
//! | 0 | 4 | magic `PPDB` |
//! | 4 | 4 | protocol version (`VERSION`) |
//! | 8 | 1 | message tag (`1` Hello, `2` Surface, `3` Frame, `4` Release) |
//! | 9 | 3 | reserved padding, must be zero |
//!
//! File descriptor conventions (`SCM_RIGHTS` ancillary data):
//! - `DmabufMsg::Hello`: 0 fds.
//! - `DmabufMsg::Surface`: exactly `slot_count` DMA-BUF fds (1 fd per slot). Each slot's
//!   image is backed by a single `VkDeviceMemory` allocation exported via
//!   `vkGetMemoryFdKHR`, which backs all planes of that slot's image (`planes[..plane_count]`).
//! - `DmabufMsg::Frame`: 1 sync fd if `has_sync_fd` is `true`, otherwise 0 fds.
//! - `DmabufMsg::Release`: 0 fds.

use crate::frame_ring;

/// 4-byte wire magic identifying PeerParty DMA-BUF messages.
pub const MAGIC: [u8; 4] = *b"PPDB";
/// Wire protocol version.
pub const VERSION: u32 = 1;
/// Maximum DRM/Vulkan memory planes per DMA-BUF image.
pub const MAX_PLANES: usize = 4;
/// Upper bound on frame width or height accepted from the wire.
pub const MAX_DIMENSION: u32 = 16384;
/// Sentinel DRM format modifier (`DRM_FORMAT_MOD_INVALID`) when no explicit modifier is used.
pub const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;
/// Linear DRM format modifier (`DRM_FORMAT_MOD_LINEAR`).
pub const DRM_FORMAT_MOD_LINEAR: u64 = 0;

const HEADER_LEN: usize = 12;
const HELLO_BODY_LEN: usize = 8;
const SURFACE_BODY_LEN: usize = 66;
const FRAME_BODY_LEN: usize = 10;
const RELEASE_BODY_LEN: usize = 5;

/// Largest encoded `DmabufMsg` payload in bytes (header + `DmabufSurface`).
pub const MAX_MSG_BYTES: usize = HEADER_LEN + SURFACE_BODY_LEN;

const TAG_HELLO: u8 = 1;
const TAG_SURFACE: u8 = 2;
const TAG_FRAME: u8 = 3;
const TAG_RELEASE: u8 = 4;

/// Offset and row stride (in bytes) of one plane within a slot's DMA-BUF allocation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DmabufPlane {
    pub offset: u32,
    pub stride: u32,
}

/// Layer -> host announcement of a newly created set of DMA-BUF capture images.
///
/// Accompanies exactly `slot_count` DMA-BUF file descriptors via `SCM_RIGHTS`: each slot
/// uses a single `VkDeviceMemory` allocation exported via `vkGetMemoryFdKHR` as 1 fd that
/// backs all `plane_count` planes of that slot's image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DmabufSurface {
    pub generation: u32,
    pub width: u32,
    pub height: u32,
    pub vk_format: u32,
    pub dxgi_format: u32,
    pub color_space: u32,
    pub drm_modifier: u64,
    pub plane_count: u8,
    pub slot_count: u8,
    pub planes: [DmabufPlane; MAX_PLANES],
}

/// Layer -> host notification that `slot` of `generation` holds a newly copied frame.
///
/// When `has_sync_fd` is `true`, 1 sync file descriptor accompanies the message via
/// `SCM_RIGHTS`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DmabufFrame {
    pub generation: u32,
    pub slot: u8,
    pub has_sync_fd: bool,
    pub seq: u32,
}

/// Host -> layer notification that the compositor has finished sampling `slot` of
/// `generation` (0 fds).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DmabufRelease {
    pub generation: u32,
    pub slot: u8,
}

/// Layer -> host initial handshake identifying the game process and player slot (0 fds).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DmabufHello {
    pub pid: u32,
    pub slot: u32,
}

/// A single message exchanged over the PeerParty DMA-BUF Unix domain socket.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DmabufMsg {
    Hello(DmabufHello),
    Surface(DmabufSurface),
    Frame(DmabufFrame),
    Release(DmabufRelease),
}

fn read_u32(buf: &[u8], off: usize) -> Option<u32> {
    let bytes: [u8; 4] = buf.get(off..off + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

fn read_u64(buf: &[u8], off: usize) -> Option<u64> {
    let bytes: [u8; 8] = buf.get(off..off + 8)?.try_into().ok()?;
    Some(u64::from_le_bytes(bytes))
}

impl DmabufMsg {
    /// Number of file descriptors expected in `SCM_RIGHTS` ancillary data for this message.
    ///
    /// - `Hello` -> `0`
    /// - `Surface(s)` -> `s.slot_count` (1 DMA-BUF fd per slot, backing all planes of that slot)
    /// - `Frame(f)` -> `1` if `f.has_sync_fd`, else `0`
    /// - `Release` -> `0`
    pub fn expected_fds(&self) -> usize {
        match self {
            DmabufMsg::Hello(_) => 0,
            DmabufMsg::Surface(s) => usize::from(s.slot_count),
            DmabufMsg::Frame(f) => usize::from(f.has_sync_fd),
            DmabufMsg::Release(_) => 0,
        }
    }

    /// Encodes this message into its fixed little-endian binary wire representation.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.encoded_len());
        self.encode_into(&mut out);
        out
    }

    /// Returns the encoded byte length of this message on the wire.
    pub fn encoded_len(&self) -> usize {
        let body_len = match self {
            DmabufMsg::Hello(_) => HELLO_BODY_LEN,
            DmabufMsg::Surface(_) => SURFACE_BODY_LEN,
            DmabufMsg::Frame(_) => FRAME_BODY_LEN,
            DmabufMsg::Release(_) => RELEASE_BODY_LEN,
        };
        HEADER_LEN + body_len
    }

    /// Appends this message's fixed little-endian binary wire representation to `out`.
    pub fn encode_into(&self, out: &mut Vec<u8>) {
        let tag = match self {
            DmabufMsg::Hello(_) => TAG_HELLO,
            DmabufMsg::Surface(_) => TAG_SURFACE,
            DmabufMsg::Frame(_) => TAG_FRAME,
            DmabufMsg::Release(_) => TAG_RELEASE,
        };
        out.extend_from_slice(&MAGIC);
        out.extend_from_slice(&VERSION.to_le_bytes());
        out.push(tag);
        out.extend_from_slice(&[0u8; 3]);
        match *self {
            DmabufMsg::Hello(h) => {
                out.extend_from_slice(&h.pid.to_le_bytes());
                out.extend_from_slice(&h.slot.to_le_bytes());
            }
            DmabufMsg::Surface(s) => {
                out.extend_from_slice(&s.generation.to_le_bytes());
                out.extend_from_slice(&s.width.to_le_bytes());
                out.extend_from_slice(&s.height.to_le_bytes());
                out.extend_from_slice(&s.vk_format.to_le_bytes());
                out.extend_from_slice(&s.dxgi_format.to_le_bytes());
                out.extend_from_slice(&s.color_space.to_le_bytes());
                out.extend_from_slice(&s.drm_modifier.to_le_bytes());
                out.push(s.plane_count);
                out.push(s.slot_count);
                for p in s.planes {
                    out.extend_from_slice(&p.offset.to_le_bytes());
                    out.extend_from_slice(&p.stride.to_le_bytes());
                }
            }
            DmabufMsg::Frame(f) => {
                out.extend_from_slice(&f.generation.to_le_bytes());
                out.push(f.slot);
                out.push(u8::from(f.has_sync_fd));
                out.extend_from_slice(&f.seq.to_le_bytes());
            }
            DmabufMsg::Release(r) => {
                out.extend_from_slice(&r.generation.to_le_bytes());
                out.push(r.slot);
            }
        }
    }

    /// Decodes and validates a binary wire message, returning `None` on any magic,
    /// version, tag, length, or bounds mismatch.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < HEADER_LEN {
            return None;
        }
        if bytes[0..4] != MAGIC {
            return None;
        }
        if read_u32(bytes, 4)? != VERSION {
            return None;
        }
        if bytes[9..12] != [0, 0, 0] {
            return None;
        }
        let tag = bytes[8];
        let body = &bytes[HEADER_LEN..];
        match tag {
            TAG_HELLO => {
                if body.len() != HELLO_BODY_LEN {
                    return None;
                }
                let pid = read_u32(body, 0)?;
                let slot = read_u32(body, 4)?;
                Some(DmabufMsg::Hello(DmabufHello { pid, slot }))
            }
            TAG_SURFACE => {
                if body.len() != SURFACE_BODY_LEN {
                    return None;
                }
                let generation = read_u32(body, 0)?;
                let width = read_u32(body, 4)?;
                let height = read_u32(body, 8)?;
                let vk_format = read_u32(body, 12)?;
                let dxgi_format = read_u32(body, 16)?;
                let color_space = read_u32(body, 20)?;
                let drm_modifier = read_u64(body, 24)?;
                let plane_count = body[32];
                let slot_count = body[33];
                if generation == 0
                    || !(1..=MAX_DIMENSION).contains(&width)
                    || !(1..=MAX_DIMENSION).contains(&height)
                    || frame_ring::bytes_per_pixel(dxgi_format).is_none()
                    || !(1..=MAX_PLANES as u8).contains(&plane_count)
                    || !(1..=frame_ring::SLOTS as u8).contains(&slot_count)
                {
                    return None;
                }
                let mut planes = [DmabufPlane::default(); MAX_PLANES];
                for (i, plane) in planes.iter_mut().enumerate() {
                    let base = 34 + i * 8;
                    plane.offset = read_u32(body, base)?;
                    plane.stride = read_u32(body, base + 4)?;
                }
                if !planes[..usize::from(plane_count)].iter().all(|p| p.stride > 0) {
                    return None;
                }
                Some(DmabufMsg::Surface(DmabufSurface {
                    generation,
                    width,
                    height,
                    vk_format,
                    dxgi_format,
                    color_space,
                    drm_modifier,
                    plane_count,
                    slot_count,
                    planes,
                }))
            }
            TAG_FRAME => {
                if body.len() != FRAME_BODY_LEN {
                    return None;
                }
                let generation = read_u32(body, 0)?;
                let slot = body[4];
                let has_sync_fd = match body[5] {
                    0 => false,
                    1 => true,
                    _ => return None,
                };
                let seq = read_u32(body, 6)?;
                if generation == 0 || usize::from(slot) >= frame_ring::SLOTS {
                    return None;
                }
                Some(DmabufMsg::Frame(DmabufFrame { generation, slot, has_sync_fd, seq }))
            }
            TAG_RELEASE => {
                if body.len() != RELEASE_BODY_LEN {
                    return None;
                }
                let generation = read_u32(body, 0)?;
                let slot = body[4];
                if generation == 0 || usize::from(slot) >= frame_ring::SLOTS {
                    return None;
                }
                Some(DmabufMsg::Release(DmabufRelease { generation, slot }))
            }
            _ => None,
        }
    }
}

/// Maps a Vulkan swapchain `VkFormat` to the corresponding `DXGI_FORMAT` accepted by
/// `frame_ring::bytes_per_pixel` (matching `hook/src/video/vkcapture.rs`).
pub fn vk_format_to_dxgi(vk_format: u32) -> Option<u32> {
    match vk_format {
        44 | 50 => Some(87), // B8G8R8A8_UNORM / SRGB
        37 | 43 => Some(28), // R8G8B8A8_UNORM / SRGB
        64 => Some(24),      // A2B10G10R10_UNORM_PACK32
        97 => Some(10),      // R16G16B16A16_SFLOAT
        _ => None,
    }
}

/// Maps a Vulkan `VkColorSpaceKHR` to `frame_ring::COLOR_SPACE_*` (matching
/// `hook/src/video/vkcapture.rs`).
pub fn vk_color_space_to_dxgi(vk_cs: u32) -> u32 {
    match vk_cs {
        1000104008 => frame_ring::COLOR_SPACE_HDR10, // VK_COLOR_SPACE_HDR10_ST2084_EXT
        1000104002 => frame_ring::COLOR_SPACE_SCRGB, // VK_COLOR_SPACE_EXTENDED_SRGB_LINEAR_EXT
        _ => frame_ring::COLOR_SPACE_SRGB,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_surface() -> DmabufSurface {
        let mut planes = [DmabufPlane::default(); MAX_PLANES];
        planes[0] = DmabufPlane { offset: 0, stride: 1920 * 4 };
        planes[1] = DmabufPlane { offset: 1920 * 1080 * 4, stride: 256 };
        DmabufSurface {
            generation: 2,
            width: 1920,
            height: 1080,
            vk_format: 44,
            dxgi_format: 87,
            color_space: frame_ring::COLOR_SPACE_SRGB,
            drm_modifier: DRM_FORMAT_MOD_LINEAR,
            plane_count: 2,
            slot_count: frame_ring::SLOTS as u8,
            planes,
        }
    }

    #[test]
    fn round_trip_all_variants_and_expected_fds() {
        let hello = DmabufMsg::Hello(DmabufHello { pid: 4242, slot: 1 });
        let enc = hello.encode();
        assert_eq!(DmabufMsg::decode(&enc), Some(hello));
        assert_eq!(hello.expected_fds(), 0);

        let surface = DmabufMsg::Surface(sample_surface());
        let enc = surface.encode();
        assert_eq!(enc.len(), MAX_MSG_BYTES);
        assert_eq!(DmabufMsg::decode(&enc), Some(surface));
        assert_eq!(surface.expected_fds(), frame_ring::SLOTS);

        let frame_sync = DmabufMsg::Frame(DmabufFrame { generation: 2, slot: 1, has_sync_fd: true, seq: 99 });
        let enc = frame_sync.encode();
        assert_eq!(DmabufMsg::decode(&enc), Some(frame_sync));
        assert_eq!(frame_sync.expected_fds(), 1);

        let frame_nosync = DmabufMsg::Frame(DmabufFrame { generation: 2, slot: 2, has_sync_fd: false, seq: 100 });
        let enc = frame_nosync.encode();
        assert_eq!(DmabufMsg::decode(&enc), Some(frame_nosync));
        assert_eq!(frame_nosync.expected_fds(), 0);

        let release = DmabufMsg::Release(DmabufRelease { generation: 2, slot: 0 });
        let enc = release.encode();
        assert_eq!(DmabufMsg::decode(&enc), Some(release));
        assert_eq!(release.expected_fds(), 0);
    }

    #[test]
    fn rejects_invalid_header_and_truncation() {
        let valid = DmabufMsg::Hello(DmabufHello { pid: 1, slot: 0 }).encode();
        assert_eq!(DmabufMsg::decode(&[]), None);
        for len in 0..valid.len() {
            assert_eq!(DmabufMsg::decode(&valid[..len]), None, "truncated len {len}");
        }
        let mut extra = valid.clone();
        extra.push(0);
        assert_eq!(DmabufMsg::decode(&extra), None, "trailing byte");

        let mut bad_magic = valid.clone();
        bad_magic[0] = b'X';
        assert_eq!(DmabufMsg::decode(&bad_magic), None);

        let mut bad_ver = valid.clone();
        bad_ver[4..8].copy_from_slice(&(VERSION + 1).to_le_bytes());
        assert_eq!(DmabufMsg::decode(&bad_ver), None);

        let mut bad_tag = valid.clone();
        bad_tag[8] = 99;
        assert_eq!(DmabufMsg::decode(&bad_tag), None);

        let mut bad_pad = valid;
        bad_pad[9] = 1;
        assert_eq!(DmabufMsg::decode(&bad_pad), None);
    }

    #[test]
    fn rejects_out_of_bounds_surface_and_frame_fields() {
        let mut s = sample_surface();
        s.generation = 0;
        assert_eq!(DmabufMsg::decode(&DmabufMsg::Surface(s).encode()), None);

        let mut s = sample_surface();
        s.width = 0;
        assert_eq!(DmabufMsg::decode(&DmabufMsg::Surface(s).encode()), None);

        let mut s = sample_surface();
        s.height = MAX_DIMENSION + 1;
        assert_eq!(DmabufMsg::decode(&DmabufMsg::Surface(s).encode()), None);

        let mut s = sample_surface();
        s.dxgi_format = 999;
        assert_eq!(DmabufMsg::decode(&DmabufMsg::Surface(s).encode()), None);

        let mut s = sample_surface();
        s.plane_count = 0;
        assert_eq!(DmabufMsg::decode(&DmabufMsg::Surface(s).encode()), None);

        let mut s = sample_surface();
        s.plane_count = (MAX_PLANES as u8) + 1;
        assert_eq!(DmabufMsg::decode(&DmabufMsg::Surface(s).encode()), None);

        let mut s = sample_surface();
        s.slot_count = 0;
        assert_eq!(DmabufMsg::decode(&DmabufMsg::Surface(s).encode()), None);

        let mut s = sample_surface();
        s.slot_count = (frame_ring::SLOTS as u8) + 1;
        assert_eq!(DmabufMsg::decode(&DmabufMsg::Surface(s).encode()), None);

        let mut s = sample_surface();
        s.planes[1].stride = 0;
        assert_eq!(DmabufMsg::decode(&DmabufMsg::Surface(s).encode()), None);

        // Invalid frame slot / generation / has_sync_fd byte.
        let mut frame = DmabufMsg::Frame(DmabufFrame { generation: 1, slot: frame_ring::SLOTS as u8, has_sync_fd: false, seq: 1 }).encode();
        assert_eq!(DmabufMsg::decode(&frame), None);
        frame[HEADER_LEN + 4] = 0;
        frame[HEADER_LEN + 5] = 2;
        assert_eq!(DmabufMsg::decode(&frame), None);

        let bad_rel = DmabufMsg::Release(DmabufRelease { generation: 1, slot: frame_ring::SLOTS as u8 }).encode();
        assert_eq!(DmabufMsg::decode(&bad_rel), None);
        let zero_gen_rel = DmabufMsg::Release(DmabufRelease { generation: 0, slot: 0 }).encode();
        assert_eq!(DmabufMsg::decode(&zero_gen_rel), None);
    }

    #[test]
    fn vulkan_format_and_color_space_mapping() {
        assert_eq!(vk_format_to_dxgi(44), Some(87));
        assert_eq!(vk_format_to_dxgi(50), Some(87));
        assert_eq!(vk_format_to_dxgi(37), Some(28));
        assert_eq!(vk_format_to_dxgi(43), Some(28));
        assert_eq!(vk_format_to_dxgi(64), Some(24));
        assert_eq!(vk_format_to_dxgi(97), Some(10));
        assert_eq!(vk_format_to_dxgi(1), None);
        for vk in [44, 50, 37, 43, 64, 97] {
            let dxgi = vk_format_to_dxgi(vk).unwrap();
            assert!(frame_ring::bytes_per_pixel(dxgi).is_some());
        }

        assert_eq!(vk_color_space_to_dxgi(1000104008), frame_ring::COLOR_SPACE_HDR10);
        assert_eq!(vk_color_space_to_dxgi(1000104002), frame_ring::COLOR_SPACE_SCRGB);
        assert_eq!(vk_color_space_to_dxgi(0), frame_ring::COLOR_SPACE_SRGB);
    }
}
