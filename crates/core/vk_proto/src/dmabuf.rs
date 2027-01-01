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
//! | 8 | 1 | message tag (`1` Hello, `2` Surface, `3` Frame, `4` Release, `5` HostCaps, `6` SurfaceReject, `7` PaceRing) |
//! | 9 | 3 | reserved padding, must be zero |
//!
//! File descriptor conventions (`SCM_RIGHTS` ancillary data):
//! - `DmabufMsg::Hello`: 0 fds.
//! - `DmabufMsg::Surface`: exactly `slot_count` DMA-BUF fds (1 fd per slot). Each slot's
//!   image is backed by a single `VkDeviceMemory` allocation exported via
//!   `vkGetMemoryFdKHR`, which backs all planes of that slot's image (`planes[..plane_count]`).
//! - `DmabufMsg::Frame`: 1 sync fd if `has_sync_fd` is `true`, otherwise 0 fds.
//! - `DmabufMsg::Release`: 0 fds.
//! - `DmabufMsg::HostCaps`: 0 fds.
//! - `DmabufMsg::SurfaceReject`: 0 fds.
//! - `DmabufMsg::PaceRing`: 1 shared-memory fd backing the slot's `RingHeader`.

use peerparty_protocol::frame_ring;

/// 4-byte wire magic identifying PeerParty DMA-BUF messages.
pub const MAGIC: [u8; 4] = *b"PPDB";
/// Wire protocol version.
pub const VERSION: u32 = 3;
/// Maximum DRM/Vulkan memory planes per DMA-BUF image.
pub const MAX_PLANES: usize = 4;
/// Maximum distinct raw Vulkan formats advertised in `DmabufHostCaps`.
pub const MAX_HOST_FORMATS: usize = 4;
/// Maximum DRM format modifiers advertised per format in `DmabufHostCaps`.
pub const MAX_MODIFIERS_PER_FORMAT: usize = 64;
/// Raw Vulkan formats imported by the Linux compositor (`B8G8R8A8_UNORM`,
/// `R8G8B8A8_UNORM`, `A2B10G10R10_UNORM_PACK32`, `R16G16B16A16_SFLOAT`).
pub const RAW_VK_FORMATS: [u32; MAX_HOST_FORMATS] = [44, 37, 64, 97];
/// Upper bound on frame width or height accepted from the wire.
pub const MAX_DIMENSION: u32 = 16384;
/// Sentinel DRM format modifier (`DRM_FORMAT_MOD_INVALID`) when no explicit modifier is used.
pub const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;
/// Linear DRM format modifier (`DRM_FORMAT_MOD_LINEAR`).
pub const DRM_FORMAT_MOD_LINEAR: u64 = 0;

const HEADER_LEN: usize = 12;
const HOST_CAPS_FIXED_LEN: usize = 34;

/// Largest encoded `DmabufMsg` payload in bytes (header + maximal `DmabufHostCaps`).
pub const MAX_MSG_BYTES: usize =
    HEADER_LEN + HOST_CAPS_FIXED_LEN + MAX_HOST_FORMATS * (4 + 2 + MAX_MODIFIERS_PER_FORMAT * 8);

const TAG_HELLO: u8 = 1;
const TAG_SURFACE: u8 = 2;
const TAG_FRAME: u8 = 3;
const TAG_RELEASE: u8 = 4;
const TAG_HOST_CAPS: u8 = 5;
const TAG_SURFACE_REJECT: u8 = 6;
const TAG_PACE_RING: u8 = 7;

/// Converts a platform `cmsghdr::cmsg_len` value (`size_t`/`usize` on glibc,
/// `socklen_t`/`u32` on musl) to `usize` without triggering `clippy::unnecessary_cast`
/// on either target libc.
#[inline]
pub fn cmsg_len_usize<T>(len: T) -> usize
where
    usize: TryFrom<T>,
{
    usize::try_from(len).unwrap_or(0)
}

/// Offset and row stride (in bytes) of one plane within a slot's DMA-BUF allocation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DmabufPlane {
    /// Byte offset of the plane within the exported `VkDeviceMemory` allocation.
    pub offset: u32,
    /// Row pitch (bytes between consecutive scanlines) of the plane.
    pub stride: u32,
}

/// Layer -> host announcement of a newly created set of DMA-BUF capture images.
///
/// Accompanies exactly `slot_count` DMA-BUF file descriptors via `SCM_RIGHTS`: each slot
/// uses a single `VkDeviceMemory` allocation exported via `vkGetMemoryFdKHR` as 1 fd that
/// backs all `plane_count` planes of that slot's image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DmabufSurface {
    /// Non-zero monotonic swapchain generation identifier.
    pub generation: u32,
    /// Frame width in pixels (`1..=MAX_DIMENSION`).
    pub width: u32,
    /// Frame height in pixels (`1..=MAX_DIMENSION`).
    pub height: u32,
    /// Raw Vulkan `VkFormat` of the exported image.
    pub vk_format: u32,
    /// Corresponding `DXGI_FORMAT` recognized by `peerparty_protocol::frame_ring`.
    pub dxgi_format: u32,
    /// Color space (`peerparty_protocol::frame_ring::COLOR_SPACE_*`).
    pub color_space: u32,
    /// DRM format modifier describing the exported image's tiling layout.
    pub drm_modifier: u64,
    /// Number of valid entries in `planes` (`1..=MAX_PLANES`).
    pub plane_count: u8,
    /// Number of ring slots and accompanying DMA-BUF fds (`1..=frame_ring::SLOTS`).
    pub slot_count: u8,
    /// Per-plane offset and stride metadata (`planes[..plane_count]`).
    pub planes: [DmabufPlane; MAX_PLANES],
    /// `true` when the exported image is stored bottom-up (OpenGL origin) and must
    /// be vertically flipped by the host compositor shader.
    pub y_flip: bool,
}

/// Layer -> host notification that `slot` of `generation` holds a newly copied frame.
///
/// When `has_sync_fd` is `true`, 1 sync file descriptor accompanies the message via
/// `SCM_RIGHTS`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DmabufFrame {
    /// Non-zero swapchain generation identifier matching the active `DmabufSurface`.
    pub generation: u32,
    /// Ring slot index containing the newly written frame.
    pub slot: u8,
    /// Whether one sync file descriptor accompanies this message via `SCM_RIGHTS`.
    pub has_sync_fd: bool,
    /// Monotonic frame sequence number.
    pub seq: u32,
}

/// Host -> layer notification that the compositor has finished sampling `slot` of
/// `generation` (0 fds).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DmabufRelease {
    /// Non-zero swapchain generation identifier.
    pub generation: u32,
    /// Ring slot index released back to the capture layer.
    pub slot: u8,
}

/// Layer -> host initial handshake identifying the game process and player slot (0 fds).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DmabufHello {
    /// Game process ID.
    pub pid: u32,
    /// PeerParty player slot index.
    pub slot: u32,
}

/// Host-supported importable DRM format modifiers for one raw Vulkan format.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DmabufFormatModifiers {
    /// Raw Vulkan `VkFormat` supported by the host compositor.
    pub vk_format: u32,
    /// Importable DRM format modifiers for `vk_format`.
    pub modifiers: Vec<u64>,
}

/// Host -> layer capability advertisement sent after `Hello` so the Vulkan capture layer
/// can negotiate tiled/compressed same-GPU DRM format modifiers with automatic fallback
/// to `DRM_FORMAT_MOD_LINEAR` on cross-GPU or unsupported setups (0 fds).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DmabufHostCaps {
    /// Vulkan `deviceUUID` of the host compositor GPU.
    pub device_uuid: [u8; 16],
    /// Vulkan `driverUUID` of the host compositor driver.
    pub driver_uuid: [u8; 16],
    /// Whether the host supports explicit DRM format modifier import.
    pub supports_modifiers: bool,
    /// Per-format modifier lists advertised by the host compositor.
    pub formats: Vec<DmabufFormatModifiers>,
}

impl DmabufHostCaps {
    /// Returns the host-supported DRM modifiers for raw Vulkan format `vk_format`, if any.
    pub fn modifiers_for(&self, vk_format: u32) -> &[u64] {
        self.formats
            .iter()
            .find(|f| f.vk_format == vk_format)
            .map_or(&[], |f| f.modifiers.as_slice())
    }
}

/// Host -> layer notification that importing `generation` failed (0 fds). When
/// `force_linear` is `true`, the layer recreates that swapchain's capture slots with
/// `DRM_FORMAT_MOD_LINEAR`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DmabufSurfaceReject {
    /// Non-zero swapchain generation identifier that failed import.
    pub generation: u32,
    /// Whether the layer should recreate the surface with `DRM_FORMAT_MOD_LINEAR`.
    pub force_linear: bool,
}

/// A single message exchanged over the PeerParty DMA-BUF Unix domain socket.
///
/// ```
/// use peerparty_vk_proto::dmabuf::{DmabufHello, DmabufMsg};
///
/// let msg = DmabufMsg::Hello(DmabufHello { pid: 4242, slot: 1 });
/// let wire = msg.encode();
/// assert_eq!(msg.expected_fds(), 0);
/// assert_eq!(DmabufMsg::decode(&wire), Some(msg));
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DmabufMsg {
    /// Layer -> host initial handshake carrying PID and player slot (0 fds).
    Hello(DmabufHello),
    /// Layer -> host announcement of a DMA-BUF capture image ring (`slot_count` fds).
    Surface(DmabufSurface),
    /// Layer -> host notification that a slot holds a new frame (0 or 1 sync fd).
    Frame(DmabufFrame),
    /// Host -> layer release notification for a sampled slot (0 fds).
    Release(DmabufRelease),
    /// Host -> layer modifier and device UUID capability advertisement (0 fds).
    HostCaps(DmabufHostCaps),
    /// Host -> layer rejection of an unimportable surface generation (0 fds).
    SurfaceReject(DmabufSurfaceReject),
    /// Host -> layer handoff of the slot's shared-memory `RingHeader` fd (1 fd via
    /// `SCM_RIGHTS`) for cross-process Linux futex VBlank frame pacing.
    PaceRing,
}

struct Writer<'a>(&'a mut Vec<u8>);

impl Writer<'_> {
    fn bytes(&mut self, s: &[u8]) {
        self.0.extend_from_slice(s);
    }
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn bool(&mut self, v: bool) {
        self.0.push(u8::from(v));
    }
    fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (head, tail) = self.0.split_at_checked(N)?;
        self.0 = tail;
        head.try_into().ok()
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.take::<1>()?[0])
    }
    fn bool(&mut self) -> Option<bool> {
        match self.u8()? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take()?))
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take()?))
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take()?))
    }
}

impl DmabufMsg {
    /// Number of file descriptors expected in `SCM_RIGHTS` ancillary data for this message.
    ///
    /// - `Hello` -> `0`
    /// - `Surface(s)` -> `s.slot_count` (1 DMA-BUF fd per slot, backing all planes of that slot)
    /// - `Frame(f)` -> `1` if `f.has_sync_fd`, else `0`
    /// - `Release` -> `0`
    /// - `HostCaps` -> `0`
    /// - `SurfaceReject` -> `0`
    /// - `PaceRing` -> `1`
    pub fn expected_fds(&self) -> usize {
        match self {
            DmabufMsg::Hello(_) => 0,
            DmabufMsg::Surface(s) => usize::from(s.slot_count),
            DmabufMsg::Frame(f) => usize::from(f.has_sync_fd),
            DmabufMsg::Release(_) => 0,
            DmabufMsg::HostCaps(_) => 0,
            DmabufMsg::SurfaceReject(_) => 0,
            DmabufMsg::PaceRing => 1,
        }
    }

    fn encoded_len(&self) -> usize {
        let payload = match self {
            DmabufMsg::Hello(_) => 8,
            DmabufMsg::Surface(_) => 67,
            DmabufMsg::Frame(_) => 10,
            DmabufMsg::Release(_) => 5,
            DmabufMsg::HostCaps(c) => {
                let mut len = 16 + 16 + 1 + 1;
                for f in c.formats.iter().take(MAX_HOST_FORMATS) {
                    len += 4 + 2 + f.modifiers.len().min(MAX_MODIFIERS_PER_FORMAT) * 8;
                }
                len
            }
            DmabufMsg::SurfaceReject(_) => 5,
            DmabufMsg::PaceRing => 0,
        };
        HEADER_LEN + payload
    }

    /// Encodes this message into its fixed little-endian binary wire representation.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.encoded_len());
        self.encode_into(&mut out);
        out
    }

    /// Appends this message's fixed little-endian binary wire representation to `out`.
    pub fn encode_into(&self, out: &mut Vec<u8>) {
        let tag = match self {
            DmabufMsg::Hello(_) => TAG_HELLO,
            DmabufMsg::Surface(_) => TAG_SURFACE,
            DmabufMsg::Frame(_) => TAG_FRAME,
            DmabufMsg::Release(_) => TAG_RELEASE,
            DmabufMsg::HostCaps(_) => TAG_HOST_CAPS,
            DmabufMsg::SurfaceReject(_) => TAG_SURFACE_REJECT,
            DmabufMsg::PaceRing => TAG_PACE_RING,
        };
        let mut w = Writer(out);
        w.bytes(&MAGIC);
        w.u32(VERSION);
        w.u8(tag);
        w.bytes(&[0u8; 3]);
        match self {
            DmabufMsg::Hello(h) => {
                w.u32(h.pid);
                w.u32(h.slot);
            }
            DmabufMsg::Surface(s) => {
                w.u32(s.generation);
                w.u32(s.width);
                w.u32(s.height);
                w.u32(s.vk_format);
                w.u32(s.dxgi_format);
                w.u32(s.color_space);
                w.u64(s.drm_modifier);
                w.u8(s.plane_count);
                w.u8(s.slot_count);
                for p in s.planes {
                    w.u32(p.offset);
                    w.u32(p.stride);
                }
                w.bool(s.y_flip);
            }
            DmabufMsg::Frame(f) => {
                w.u32(f.generation);
                w.u8(f.slot);
                w.bool(f.has_sync_fd);
                w.u32(f.seq);
            }
            DmabufMsg::Release(r) => {
                w.u32(r.generation);
                w.u8(r.slot);
            }
            DmabufMsg::HostCaps(c) => {
                w.bytes(&c.device_uuid);
                w.bytes(&c.driver_uuid);
                w.bool(c.supports_modifiers);
                let fmt_count = c.formats.len().min(MAX_HOST_FORMATS);
                w.u8(fmt_count as u8);
                for f in c.formats.iter().take(fmt_count) {
                    w.u32(f.vk_format);
                    let mod_count = f.modifiers.len().min(MAX_MODIFIERS_PER_FORMAT);
                    w.u16(mod_count as u16);
                    for &m in f.modifiers.iter().take(mod_count) {
                        w.u64(m);
                    }
                }
            }
            DmabufMsg::SurfaceReject(r) => {
                w.u32(r.generation);
                w.bool(r.force_linear);
            }
            DmabufMsg::PaceRing => {}
        }
    }

    /// Decodes and validates a binary wire message, returning `None` on any magic,
    /// version, tag, length, or bounds mismatch.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut r = Reader(bytes);
        if r.take::<4>()? != MAGIC || r.u32()? != VERSION {
            return None;
        }
        let tag = r.u8()?;
        if r.take::<3>()? != [0, 0, 0] {
            return None;
        }
        let msg = match tag {
            TAG_HELLO => DmabufMsg::Hello(DmabufHello {
                pid: r.u32()?,
                slot: r.u32()?,
            }),
            TAG_SURFACE => {
                let generation = r.u32()?;
                let width = r.u32()?;
                let height = r.u32()?;
                let vk_format = r.u32()?;
                let dxgi_format = r.u32()?;
                let color_space = r.u32()?;
                let drm_modifier = r.u64()?;
                let plane_count = r.u8()?;
                let slot_count = r.u8()?;
                let (expected_dxgi, bpp) = vk_format_dxgi_and_bpp(vk_format)?;
                if generation == 0
                    || !(1..=MAX_DIMENSION).contains(&width)
                    || !(1..=MAX_DIMENSION).contains(&height)
                    || expected_dxgi != dxgi_format
                    || !(1..=MAX_PLANES as u8).contains(&plane_count)
                    || !(1..=frame_ring::SLOTS as u8).contains(&slot_count)
                {
                    return None;
                }
                let mut planes = [DmabufPlane::default(); MAX_PLANES];
                for plane in &mut planes {
                    plane.offset = r.u32()?;
                    plane.stride = r.u32()?;
                }
                let y_flip = r.bool()?;
                if !planes
                    .iter()
                    .take(usize::from(plane_count))
                    .all(|p| p.stride > 0)
                {
                    return None;
                }
                if drm_modifier == DRM_FORMAT_MOD_LINEAR {
                    let min_stride = u64::from(width).checked_mul(u64::from(bpp))?;
                    if planes
                        .first()
                        .is_none_or(|p| u64::from(p.stride) < min_stride)
                    {
                        return None;
                    }
                }
                DmabufMsg::Surface(DmabufSurface {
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
                    y_flip,
                })
            }
            TAG_FRAME => {
                let generation = r.u32()?;
                let slot = r.u8()?;
                let has_sync_fd = r.bool()?;
                let seq = r.u32()?;
                if generation == 0 || usize::from(slot) >= frame_ring::SLOTS {
                    return None;
                }
                DmabufMsg::Frame(DmabufFrame {
                    generation,
                    slot,
                    has_sync_fd,
                    seq,
                })
            }
            TAG_RELEASE => {
                let generation = r.u32()?;
                let slot = r.u8()?;
                if generation == 0 || usize::from(slot) >= frame_ring::SLOTS {
                    return None;
                }
                DmabufMsg::Release(DmabufRelease { generation, slot })
            }
            TAG_HOST_CAPS => {
                let device_uuid = r.take::<16>()?;
                let driver_uuid = r.take::<16>()?;
                let supports_modifiers = r.bool()?;
                let fmt_count = usize::from(r.u8()?);
                if fmt_count > MAX_HOST_FORMATS {
                    return None;
                }
                let mut formats = Vec::with_capacity(fmt_count);
                for _ in 0..fmt_count {
                    let vk_format = r.u32()?;
                    let mod_count = usize::from(r.u16()?);
                    if mod_count > MAX_MODIFIERS_PER_FORMAT {
                        return None;
                    }
                    let mut modifiers = Vec::with_capacity(mod_count);
                    for _ in 0..mod_count {
                        modifiers.push(r.u64()?);
                    }
                    formats.push(DmabufFormatModifiers {
                        vk_format,
                        modifiers,
                    });
                }
                DmabufMsg::HostCaps(DmabufHostCaps {
                    device_uuid,
                    driver_uuid,
                    supports_modifiers,
                    formats,
                })
            }
            TAG_SURFACE_REJECT => {
                let generation = r.u32()?;
                let force_linear = r.bool()?;
                if generation == 0 {
                    return None;
                }
                DmabufMsg::SurfaceReject(DmabufSurfaceReject {
                    generation,
                    force_linear,
                })
            }
            TAG_PACE_RING => DmabufMsg::PaceRing,
            _ => return None,
        };
        r.0.is_empty().then_some(msg)
    }
}

/// Normalizes a supported Vulkan swapchain format to its raw UNORM/float twin imported by
/// the Linux compositor (`SRGB` twins map to `UNORM` so producer and consumer negotiate
/// identical `VkFormat` modifiers while `vkCmdCopyImage` performs a raw bit copy).
pub fn vk_format_raw_unorm(vk_format: u32) -> Option<u32> {
    match vk_format {
        44 | 50 => Some(44), // B8G8R8A8_UNORM
        37 | 43 => Some(37), // R8G8B8A8_UNORM
        64 => Some(64),      // A2B10G10R10_UNORM_PACK32
        97 => Some(97),      // R16G16B16A16_SFLOAT
        _ => None,
    }
}

/// Maps a Vulkan swapchain `VkFormat` to the corresponding `DXGI_FORMAT` accepted by
/// `frame_ring::bytes_per_pixel` (matching `hook_video/src/video/vkcapture.rs`).
pub fn vk_format_to_dxgi(vk_format: u32) -> Option<u32> {
    match vk_format {
        44 | 50 => Some(87), // B8G8R8A8_UNORM / SRGB
        37 | 43 => Some(28), // R8G8B8A8_UNORM / SRGB
        64 => Some(24),      // A2B10G10R10_UNORM_PACK32
        97 => Some(10),      // R16G16B16A16_SFLOAT
        _ => None,
    }
}

/// Maps a Vulkan swapchain `VkFormat` to `(DXGI_FORMAT, bytes_per_pixel)` for CPU
/// readback and surface metadata.
pub fn vk_format_dxgi_and_bpp(vk_format: u32) -> Option<(u32, u32)> {
    let dxgi = vk_format_to_dxgi(vk_format)?;
    let bpp = frame_ring::bytes_per_pixel(dxgi)?;
    Some((dxgi, bpp))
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
        planes[0] = DmabufPlane {
            offset: 0,
            stride: 1920 * 4,
        };
        planes[1] = DmabufPlane {
            offset: 1920 * 1080 * 4,
            stride: 256,
        };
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
            y_flip: false,
        }
    }

    #[test]
    fn round_trip_all_variants_and_expected_fds() {
        let hello = DmabufMsg::Hello(DmabufHello { pid: 4242, slot: 1 });
        let enc = hello.encode();
        assert_eq!(hello.expected_fds(), 0);
        assert_eq!(DmabufMsg::decode(&enc), Some(hello));

        let surface = DmabufMsg::Surface(sample_surface());
        let enc = surface.encode();
        assert!(enc.len() <= MAX_MSG_BYTES);
        assert_eq!(DmabufMsg::decode(&enc), Some(surface));
        assert_eq!(
            DmabufMsg::Surface(sample_surface()).expected_fds(),
            frame_ring::SLOTS
        );

        let mut flipped = sample_surface();
        flipped.y_flip = true;
        let flipped_msg = DmabufMsg::Surface(flipped);
        let flipped_enc = flipped_msg.encode();
        assert_eq!(DmabufMsg::decode(&flipped_enc), Some(flipped_msg));
        let mut bad_flip = flipped_enc;
        *bad_flip.last_mut().unwrap() = 2;
        assert_eq!(DmabufMsg::decode(&bad_flip), None);

        let frame_sync = DmabufMsg::Frame(DmabufFrame {
            generation: 2,
            slot: 1,
            has_sync_fd: true,
            seq: 99,
        });
        let enc = frame_sync.encode();
        assert_eq!(DmabufMsg::decode(&enc), Some(frame_sync));
        assert_eq!(
            DmabufMsg::Frame(DmabufFrame {
                generation: 2,
                slot: 1,
                has_sync_fd: true,
                seq: 99
            })
            .expected_fds(),
            1
        );

        let frame_nosync = DmabufMsg::Frame(DmabufFrame {
            generation: 2,
            slot: 2,
            has_sync_fd: false,
            seq: 100,
        });
        let enc = frame_nosync.encode();
        assert_eq!(DmabufMsg::decode(&enc), Some(frame_nosync));
        assert_eq!(
            DmabufMsg::Frame(DmabufFrame {
                generation: 2,
                slot: 2,
                has_sync_fd: false,
                seq: 100
            })
            .expected_fds(),
            0
        );

        let release = DmabufMsg::Release(DmabufRelease {
            generation: 2,
            slot: 0,
        });
        let enc = release.encode();
        assert_eq!(DmabufMsg::decode(&enc), Some(release));
        assert_eq!(
            DmabufMsg::Release(DmabufRelease {
                generation: 2,
                slot: 0
            })
            .expected_fds(),
            0
        );

        let caps = DmabufHostCaps {
            device_uuid: [0x11; 16],
            driver_uuid: [0x22; 16],
            supports_modifiers: true,
            formats: vec![
                DmabufFormatModifiers {
                    vk_format: 44,
                    modifiers: vec![0x0200_0000_0000_0001, DRM_FORMAT_MOD_LINEAR],
                },
                DmabufFormatModifiers {
                    vk_format: 37,
                    modifiers: vec![DRM_FORMAT_MOD_LINEAR],
                },
            ],
        };
        let caps_msg = DmabufMsg::HostCaps(caps.clone());
        let enc = caps_msg.encode();
        assert!(enc.len() <= MAX_MSG_BYTES);
        assert_eq!(caps_msg.expected_fds(), 0);
        assert_eq!(DmabufMsg::decode(&enc), Some(caps_msg));
        assert_eq!(
            caps.modifiers_for(44),
            &[0x0200_0000_0000_0001, DRM_FORMAT_MOD_LINEAR]
        );
        assert_eq!(caps.modifiers_for(97), &[]);

        let reject = DmabufMsg::SurfaceReject(DmabufSurfaceReject {
            generation: 3,
            force_linear: true,
        });
        let enc = reject.encode();
        assert_eq!(reject.expected_fds(), 0);
        assert_eq!(DmabufMsg::decode(&enc), Some(reject));
    }

    #[test]
    fn rejects_invalid_header_and_truncation() {
        let valid = DmabufMsg::Hello(DmabufHello { pid: 1, slot: 0 }).encode();
        assert_eq!(DmabufMsg::decode(&[]), None);
        for len in 0..valid.len() {
            assert_eq!(
                DmabufMsg::decode(&valid[..len]),
                None,
                "truncated len {len}"
            );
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

        // Mismatched vk_format / dxgi_format pair and unsupported vk_format.
        let mut s = sample_surface();
        s.vk_format = 44; // BGRA8 -> expects dxgi 87
        s.dxgi_format = 28; // RGBA8
        assert_eq!(DmabufMsg::decode(&DmabufMsg::Surface(s).encode()), None);

        let mut s = sample_surface();
        s.vk_format = 1; // unsupported VkFormat
        assert_eq!(DmabufMsg::decode(&DmabufMsg::Surface(s).encode()), None);

        // Valid SRGB twin pair (vk_format 50 -> dxgi 87).
        let mut s = sample_surface();
        s.vk_format = 50;
        s.dxgi_format = 87;
        assert!(DmabufMsg::decode(&DmabufMsg::Surface(s).encode()).is_some());

        // Linear modifier requires planes[0].stride >= width * bpp.
        let mut s = sample_surface();
        s.drm_modifier = DRM_FORMAT_MOD_LINEAR;
        s.planes[0].stride = s.width * 4 - 1;
        assert_eq!(DmabufMsg::decode(&DmabufMsg::Surface(s).encode()), None);

        let mut s = sample_surface();
        s.drm_modifier = DRM_FORMAT_MOD_LINEAR;
        s.vk_format = 97; // R16G16B16A16_SFLOAT (bpp = 8)
        s.dxgi_format = 10;
        s.planes[0].stride = s.width * 4;
        assert_eq!(DmabufMsg::decode(&DmabufMsg::Surface(s).encode()), None);
        s.planes[0].stride = s.width * 8;
        assert!(DmabufMsg::decode(&DmabufMsg::Surface(s).encode()).is_some());

        // Non-linear modifier does not enforce linear plane 0 stride bound.
        let mut s = sample_surface();
        s.drm_modifier = 0x0200_0000_0000_0001;
        s.planes[0].stride = 1;
        assert!(DmabufMsg::decode(&DmabufMsg::Surface(s).encode()).is_some());

        // Invalid frame slot / generation / has_sync_fd byte.
        let mut frame = DmabufMsg::Frame(DmabufFrame {
            generation: 1,
            slot: frame_ring::SLOTS as u8,
            has_sync_fd: false,
            seq: 1,
        })
        .encode();
        assert_eq!(DmabufMsg::decode(&frame), None);
        frame[HEADER_LEN + 4] = 0;
        frame[HEADER_LEN + 5] = 2;
        assert_eq!(DmabufMsg::decode(&frame), None);

        let bad_rel = DmabufMsg::Release(DmabufRelease {
            generation: 1,
            slot: frame_ring::SLOTS as u8,
        })
        .encode();
        assert_eq!(DmabufMsg::decode(&bad_rel), None);
        let zero_gen_rel = DmabufMsg::Release(DmabufRelease {
            generation: 0,
            slot: 0,
        })
        .encode();
        assert_eq!(DmabufMsg::decode(&zero_gen_rel), None);

        // Invalid HostCaps / SurfaceReject fields.
        let mut caps_bytes = DmabufMsg::HostCaps(DmabufHostCaps {
            device_uuid: [1; 16],
            driver_uuid: [2; 16],
            supports_modifiers: true,
            formats: vec![DmabufFormatModifiers {
                vk_format: 44,
                modifiers: vec![0],
            }],
        })
        .encode();
        assert_eq!(DmabufMsg::decode(&caps_bytes[..caps_bytes.len() - 1]), None);
        caps_bytes.push(0);
        assert_eq!(DmabufMsg::decode(&caps_bytes), None);
        let mut bad_bool = DmabufMsg::HostCaps(DmabufHostCaps {
            device_uuid: [0; 16],
            driver_uuid: [0; 16],
            supports_modifiers: false,
            formats: Vec::new(),
        })
        .encode();
        bad_bool[HEADER_LEN + 32] = 2;
        assert_eq!(DmabufMsg::decode(&bad_bool), None);
        bad_bool[HEADER_LEN + 32] = 1;
        bad_bool[HEADER_LEN + 33] = (MAX_HOST_FORMATS as u8) + 1;
        assert_eq!(DmabufMsg::decode(&bad_bool), None);

        let zero_rej = DmabufMsg::SurfaceReject(DmabufSurfaceReject {
            generation: 0,
            force_linear: true,
        })
        .encode();
        assert_eq!(DmabufMsg::decode(&zero_rej), None);
        let mut bad_rej = DmabufMsg::SurfaceReject(DmabufSurfaceReject {
            generation: 1,
            force_linear: true,
        })
        .encode();
        bad_rej[HEADER_LEN + 4] = 2;
        assert_eq!(DmabufMsg::decode(&bad_rej), None);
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
        assert_eq!(vk_format_dxgi_and_bpp(44), Some((87, 4)));
        assert_eq!(vk_format_dxgi_and_bpp(50), Some((87, 4)));
        assert_eq!(vk_format_dxgi_and_bpp(37), Some((28, 4)));
        assert_eq!(vk_format_dxgi_and_bpp(43), Some((28, 4)));
        assert_eq!(vk_format_dxgi_and_bpp(64), Some((24, 4)));
        assert_eq!(vk_format_dxgi_and_bpp(97), Some((10, 8)));
        assert_eq!(vk_format_dxgi_and_bpp(1), None);
        for vk in [44, 50, 37, 43, 64, 97] {
            let dxgi = vk_format_to_dxgi(vk).unwrap();
            assert!(frame_ring::bytes_per_pixel(dxgi).is_some());
            let raw = vk_format_raw_unorm(vk).unwrap();
            assert!(RAW_VK_FORMATS.contains(&raw));
        }
        assert_eq!(vk_format_raw_unorm(50), Some(44));
        assert_eq!(vk_format_raw_unorm(43), Some(37));
        assert_eq!(vk_format_raw_unorm(1), None);

        assert_eq!(
            vk_color_space_to_dxgi(1000104008),
            frame_ring::COLOR_SPACE_HDR10
        );
        assert_eq!(
            vk_color_space_to_dxgi(1000104002),
            frame_ring::COLOR_SPACE_SCRGB
        );
        assert_eq!(vk_color_space_to_dxgi(0), frame_ring::COLOR_SPACE_SRGB);
    }

    #[test]
    fn pace_ring_round_trip_and_validation() {
        let msg = DmabufMsg::PaceRing;
        assert_eq!(msg.expected_fds(), 1);
        let enc = msg.encode();
        assert_eq!(enc.len(), HEADER_LEN);
        assert_eq!(DmabufMsg::decode(&enc), Some(DmabufMsg::PaceRing));
        let mut with_trailing = enc.clone();
        with_trailing.push(0);
        assert_eq!(DmabufMsg::decode(&with_trailing), None);
    }

    #[test]
    fn cmsg_len_usize_handles_u32_and_usize() {
        assert_eq!(cmsg_len_usize(0u32), 0);
        assert_eq!(cmsg_len_usize(24u32), 24);
        assert_eq!(cmsg_len_usize(24usize), 24);
    }
}
