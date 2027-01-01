//! Frames that reach PeerParty as pixels in memory, for the session's window: a plain
//! Direct3D 9 game's (its device can't share a texture), and every game's when the
//! session asks for pixels (`capture::pixels`: a game under Wine, whose Windows shared
//! textures a native Linux window can't open).
//!
//! `CpuFrames::deliver` takes one frame's rows and puts them where the session reads
//! them:
//!
//! - Pixels asked for: a file of this hook's own next to the session's ring block
//!   (`PixelFile`), `frame_ring::SLOTS` slots of the frame's rows, reported in a
//!   `surface` with its path. A slot is written only when the ring says it's free
//!   (`RingHeader::pick`), and published once written; there are no fences.
//! - Otherwise: uploaded into the shared textures of a `D3d11Ring` on a Direct3D 11
//!   device of PeerParty's own, as a Vulkan or OpenGL game's frames are copied there.

use peerparty_base::com::ComPtr;
use peerparty_base::com::d3d11::{ID3D11Device, ID3D11DeviceContext};
use peerparty_base::sync::traced::Mutex;
use std::sync::Arc;

use peerparty_protocol::frame_ring::{bytes_per_pixel, pixels_size, slot_bytes};
use peerparty_protocol::ipc::SurfaceMsg;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};

use super::capture::d3d11_ring::{D3d11Ring, private_device};
use super::capture::{self, Kind, typeless};
use crate::log;

/// One generation's pixel file, mapped for writing. The file goes when its last handle
/// does (the session maps it itself, and keeps its own view).
pub struct PixelFile {
    pub generation: u32,
    pub kind: Kind,
    pub stride: u32,
    slot: usize,
    /// As the session names it (a Linux path under Wine).
    pub path: String,
    file: HANDLE,
    map: HANDLE,
    view: *mut u8,
}

// SAFETY: `file`, `map`, and `view` are owned by `PixelFile` and immutable after creation until drop.
unsafe impl Send for PixelFile {}
// SAFETY: `view`, `file`, `map` are immutable after creation; `write`/`deliver_slot`
// write only into slots exclusively acquired through `capture::pick`.
unsafe impl Sync for PixelFile {}

use peerparty_base::wide_str as wide;

impl PixelFile {
    /// A file in `dir` (the session's directory, as it names it) for frames of `kind`.
    pub fn create(dir: &str, kind: Kind) -> Option<PixelFile> {
        use windows_sys::Win32::Storage::FileSystem::{
            CREATE_ALWAYS, CreateFileW, FILE_ATTRIBUTE_TEMPORARY, FILE_FLAG_DELETE_ON_CLOSE,
            FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_ALL_ACCESS, MapViewOfFile, PAGE_READWRITE,
        };
        let stride = kind.width.checked_mul(bytes_per_pixel(kind.format)?)?;
        let (Some(size), Some(slot)) = (
            pixels_size(stride, kind.height),
            slot_bytes(stride, kind.height),
        ) else {
            log!(
                "video: no pixel file for {}x{} frames: too big for this process to map",
                kind.width,
                kind.height
            );
            return None;
        };
        let generation = capture::next_generation();
        let sep = if dir.contains('\\') && !dir.contains('/') {
            '\\'
        } else {
            '/'
        };
        // A random part too: copies in Wine prefixes of their own can share a process id.
        let token_buf = format_token_hex(&crate::util::crypto::random_bytes(4));
        let token = std::str::from_utf8(&token_buf).unwrap_or("00000000");
        let path = format!(
            "{}{sep}pixels-{}-{token}-{generation}",
            dir.trim_end_matches(['/', '\\']),
            std::process::id()
        );
        let local = crate::sys::wine::windows_path(&path).into_owned();
        // SAFETY: `wide(&local)` is a valid NUL-terminated path and flags match Win32 `CreateFileW`.
        let file = unsafe {
            CreateFileW(
                wide(&local).as_ptr(),
                0x8000_0000 | 0x4000_0000, // GENERIC_READ | GENERIC_WRITE
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                CREATE_ALWAYS,
                FILE_ATTRIBUTE_TEMPORARY | FILE_FLAG_DELETE_ON_CLOSE,
                std::ptr::null_mut(),
            )
        };
        if file == INVALID_HANDLE_VALUE || file.is_null() {
            log!("video: the frames' pixel file {local} couldn't be made");
            return None;
        }
        // SAFETY: `file` is a valid open file handle checked above.
        let map = unsafe {
            CreateFileMappingW(
                file,
                std::ptr::null(),
                PAGE_READWRITE,
                (size as u64 >> 32) as u32,
                size as u32,
                std::ptr::null(),
            )
        };
        if map.is_null() {
            // SAFETY: `file` is a valid open file handle being closed on error.
            unsafe { CloseHandle(file) };
            log!("video: the frames' pixel file couldn't be sized to {size} bytes");
            return None;
        }
        // SAFETY: `map` is a valid mapping handle of `size` bytes.
        let view = unsafe { MapViewOfFile(map, FILE_MAP_ALL_ACCESS, 0, 0, size) }.Value as *mut u8;
        if view.is_null() {
            // SAFETY: `map` and `file` are valid open handles being closed on error.
            unsafe {
                CloseHandle(map);
                CloseHandle(file);
            }
            return None;
        }
        Some(PixelFile {
            generation,
            kind,
            stride,
            slot,
            path,
            file,
            map,
            view,
        })
    }

    /// Lets go of the mapping (a whole generation of frames, hundreds of megabytes of
    /// address space at 4K), keeping only the file handle so the file stays for a session
    /// that maps it late.
    fn into_file(mut self) -> RetiredFile {
        use windows_sys::Win32::System::Memory::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};
        // SAFETY: `self.view` and `self.map` are valid handles owned by `self`.
        unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.view.cast(),
            });
            CloseHandle(self.map);
        }
        self.view = std::ptr::null_mut();
        self.map = std::ptr::null_mut();
        let file = std::mem::replace(&mut self.file, std::ptr::null_mut());
        RetiredFile(file)
    }

    /// Copies a frame's rows (`pitch` bytes apart at `bits`) into `slot`.
    ///
    /// # Safety
    /// `bits` must hold `kind.height` rows of at least `stride` bytes, `pitch` apart.
    pub unsafe fn write(&self, slot: usize, bits: *const u8, pitch: usize) {
        let row = self.stride as usize;
        if bits.is_null() || pitch < row {
            return;
        }
        // SAFETY: `slot` is in bounds of the mapped pixel file.
        let base = unsafe { self.view.add(slot * self.slot) };
        if pitch == row {
            // SAFETY: Caller guarantees `bits` is readable for `row * height` bytes and `base` has slot capacity.
            unsafe { std::ptr::copy_nonoverlapping(bits, base, row * self.kind.height as usize) };
            return;
        }
        for y in 0..self.kind.height as usize {
            // SAFETY: Row `y` is in bounds of both `bits` and `base` per caller contract.
            unsafe { std::ptr::copy_nonoverlapping(bits.add(y * pitch), base.add(y * row), row) };
        }
    }

    /// Copies a bottom-up frame's rows (`pitch` bytes apart at `bits`) into `slot`,
    /// flipping vertically in a single pass without an intermediate frame buffer.
    ///
    /// # Safety
    /// `bits` must hold `kind.height` rows of at least `stride` bytes, `pitch` apart.
    pub unsafe fn write_flipped(&self, slot: usize, bits: *const u8, pitch: usize) {
        let row = self.stride as usize;
        if bits.is_null() || pitch < row {
            return;
        }
        let h = self.kind.height as usize;
        // SAFETY: `slot` is in bounds of the mapped pixel file.
        let base = unsafe { self.view.add(slot * self.slot) };
        for y in 0..h {
            let src_y = h - 1 - y;
            // SAFETY: `src_y` and `y` are both in `0..h`; caller guarantees `bits` holds `h` rows.
            unsafe {
                std::ptr::copy_nonoverlapping(bits.add(src_y * pitch), base.add(y * row), row);
            }
        }
    }

    /// Picks a free ring slot, copies a frame's rows into it, and publishes it.
    /// Safe to invoke concurrently from a worker thread without holding `CpuFrames`.
    ///
    /// # Safety
    /// `bits` must hold `kind.height` rows of at least `stride` bytes, `pitch` apart.
    pub unsafe fn deliver_slot(&self, bits: *const u8, pitch: usize) -> bool {
        let Some(slot) = capture::pick(self.generation, u64::MAX) else {
            return false;
        };
        // SAFETY: Caller satisfies `write`'s preconditions and `slot` is exclusively owned.
        unsafe { self.write(slot, bits, pitch) };
        capture::publish(self.generation, slot, 0);
        true
    }

    /// Tells the session about it.
    pub fn report_replacing(&self, replacing: Option<u32>, api: &str) {
        let Kind {
            width,
            height,
            format,
            color_space,
        } = self.kind;
        log!(
            "video: frames for the session's window as {width}x{height} pixels (format {format}, colour space {color_space}, {api}, set {})",
            self.generation
        );
        capture::announce_surface(
            SurfaceMsg {
                pid: std::process::id(),
                generation: self.generation,
                textures: Vec::new(),
                content: 0,
                release: 0,
                width,
                height,
                format,
                api: api.to_string(),
                color_space,
                pixels: Some(self.path.clone()),
                stride: self.stride,
            },
            replacing,
        );
    }
}

impl Drop for PixelFile {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Memory::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};
        // SAFETY: Non-null handles are uniquely owned by this `PixelFile` and released once on drop.
        unsafe {
            if !self.view.is_null() {
                UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: self.view.cast(),
                });
            }
            if !self.map.is_null() {
                CloseHandle(self.map);
            }
            if !self.file.is_null() {
                CloseHandle(self.file);
            }
        }
    }
}

/// A retired generation's pixel file: only its handle (the file is deleted when it goes).
struct RetiredFile(HANDLE);

// SAFETY: `HANDLE` is an OS kernel handle safe to transfer across threads.
unsafe impl Send for RetiredFile {}

impl Drop for RetiredFile {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a valid file handle owned by this `RetiredFile`.
        unsafe { CloseHandle(self.0) };
    }
}

/// Either a uniquely owned retired file handle or an `Arc` still shared with a worker.
#[expect(
    dead_code,
    reason = "held solely to keep retired pixel file handles alive"
)]
enum Retired {
    File(RetiredFile),
    Pending(Arc<PixelFile>),
}

/// The files of the two generations before the current one, kept so the session can
/// still map them if its `surface` came late.
static RETIRED: Mutex<Vec<Retired>> = Mutex::new("video.pixels.retired", Vec::new());

fn retire(f: Arc<PixelFile>) {
    let entry = match Arc::try_unwrap(f) {
        Ok(f) => Retired::File(f.into_file()),
        Err(f) => Retired::Pending(f),
    };
    let mut r = crate::sys::lock(&RETIRED);
    r.push(entry);
    while r.len() > 2 {
        r.remove(0);
    }
}

enum Target {
    None,
    Textures(D3d11Ring),
    File(Arc<PixelFile>),
}

/// Where a copy's frames in memory go (see the module's notes).
pub struct CpuFrames {
    luid: Option<(u32, i32)>,
    api: &'static str,
    private: Option<(ComPtr<ID3D11Device>, ComPtr<ID3D11DeviceContext>)>,
    target: Target,
    /// The frames the target is for, also when it couldn't be made (not retried every
    /// frame), whether that was as pixels, and for which session setup (`epoch`).
    made_for: Option<(Kind, bool, u64)>,
    /// Previous capture generation being replaced on the first `ensure` after a parent
    /// pipeline rebuild (e.g. D3D9 device resize).
    pending_replacing: Option<u32>,
}

// SAFETY: `CpuFrames` owns its D3D11 device/context and target resources and is used sequentially from the render/capture path.
unsafe impl Send for CpuFrames {}

impl CpuFrames {
    /// For frames of graphics `api`, shared textures made on the adapter `luid` (the
    /// default one when None).
    pub fn new(luid: Option<(u32, i32)>, api: &'static str) -> CpuFrames {
        CpuFrames {
            luid,
            api,
            private: None,
            target: Target::None,
            made_for: None,
            pending_replacing: None,
        }
    }

    pub(in crate::video) fn set_replacing(&mut self, replacing: Option<u32>) {
        self.pending_replacing = replacing;
    }

    pub(in crate::video) fn generation(&self) -> Option<u32> {
        match &self.target {
            Target::None => None,
            Target::Textures(r) => Some(r.generation),
            Target::File(f) => Some(f.generation),
        }
    }

    fn ensure(&mut self, kind: Kind) -> bool {
        let pixels = capture::pixels();
        let epoch = capture::epoch();
        if self.made_for == Some((kind, pixels, epoch)) {
            return !matches!(self.target, Target::None);
        }
        let prev_gen = self.generation().or_else(|| self.pending_replacing.take());
        match std::mem::replace(&mut self.target, Target::None) {
            Target::File(f) => retire(f),
            Target::Textures(r) => drop(r),
            Target::None => {}
        }
        self.made_for = Some((kind, pixels, epoch));
        if pixels {
            let Some(dir) = capture::pixel_dir() else {
                log!(
                    "video: pixels asked for, but the ring block isn't a file; no frames for the session"
                );
                return false;
            };
            if let Some(f) = PixelFile::create(&dir, kind) {
                f.report_replacing(prev_gen, self.api);
                self.target = Target::File(Arc::new(f));
            }
        } else {
            if self.private.is_none() {
                // SAFETY: `private_device` returns newly created owned COM pointers or null.
                self.private = private_device(self.luid).and_then(|(d, c)| unsafe {
                    Some((ComPtr::from_raw(d)?, ComPtr::from_raw(c)?))
                });
            }
            let Some((device, _)) = self.private.as_ref() else {
                return false;
            };
            if let Some(mut r) = D3d11Ring::new(
                device.as_raw(),
                kind.width,
                kind.height,
                typeless(kind.format),
                0x08 | 0x20,
            ) {
                r.color_space = kind.color_space;
                r.report_replacing(prev_gen, self.api);
                self.target = Target::Textures(r);
            }
        }
        !matches!(self.target, Target::None)
    }

    /// Ensures a pixel-file target exists for `kind` and returns a shared handle so a
    /// worker thread can copy pixels outside the `CpuFrames` mutex while the render thread
    /// checks `capture::has_free_slot` lock-free.
    pub fn prepare_file(&mut self, kind: Kind) -> Option<Arc<PixelFile>> {
        if !self.ensure(kind) {
            return None;
        }
        match &self.target {
            Target::File(f) => Some(Arc::clone(f)),
            _ => None,
        }
    }

    /// Whether a frame of `kind` would be taken now (somewhere to put it, a slot free):
    /// when not, the game's frame needn't be read back at all.
    pub fn wants(&mut self, kind: Kind) -> bool {
        if !self.ensure(kind) {
            return false;
        }
        match &self.target {
            Target::Textures(r) => r.has_free_slot(),
            Target::File(f) => capture::has_free_slot(f.generation, u64::MAX, u64::MAX),
            Target::None => false,
        }
    }

    /// Puts a frame of `kind` (its rows `pitch` bytes apart at `bits`) where the session
    /// reads it, and publishes it. Whether it was taken.
    ///
    /// # Safety
    /// `bits` must hold `kind.height` rows of `kind.width` pixels, `pitch` apart.
    pub unsafe fn deliver(&mut self, kind: Kind, bits: *const u8, pitch: usize) -> bool {
        if bits.is_null() || !self.ensure(kind) {
            return false;
        }
        match &mut self.target {
            Target::Textures(r) => {
                let Some(pitch_u32) = valid_texture_pitch(kind, pitch) else {
                    return false;
                };
                let Some(slot) = r.pick() else { return false };
                let Some(tex) = r.textures.get(slot) else {
                    return false;
                };
                // SAFETY: `bits` is valid for `kind.height` rows of `pitch_u32` bytes per caller contract.
                unsafe {
                    r.ctx.update_subresource(tex, 0, bits.cast(), pitch_u32, 0);
                }
                r.finish(slot);
                true
            }
            // SAFETY: Caller satisfies `deliver_slot` preconditions.
            Target::File(f) => unsafe { f.deliver_slot(bits, pitch) },
            Target::None => false,
        }
    }

    /// Puts a bottom-up frame of `kind` where the session reads it, flipping rows directly
    /// into the pixel file without an intermediate full-frame copy when in pixel mode.
    ///
    /// # Safety
    /// `bits` must hold `kind.height` rows of `kind.width` pixels, `pitch` apart.
    pub unsafe fn deliver_flipped(
        &mut self,
        kind: Kind,
        bits: *const u8,
        pitch: usize,
        scratch: &mut Vec<u8>,
    ) -> bool {
        if bits.is_null() || !self.ensure(kind) {
            return false;
        }
        match &mut self.target {
            Target::File(f) => {
                let Some(slot) = capture::pick(f.generation, u64::MAX) else {
                    return false;
                };
                // SAFETY: Caller satisfies `write_flipped` preconditions and `slot` is exclusively owned.
                unsafe { f.write_flipped(slot, bits, pitch) };
                capture::publish(f.generation, slot, 0);
                true
            }
            Target::Textures(r) => {
                let Some(bpp) = bytes_per_pixel(kind.format) else {
                    return false;
                };
                let Some(row) = (kind.width as usize).checked_mul(bpp as usize) else {
                    return false;
                };
                let h = kind.height as usize;
                let Some(need) = row.checked_mul(h) else {
                    return false;
                };
                if row == 0 || h == 0 || pitch < row {
                    return false;
                }
                let Ok(row_u32) = u32::try_from(row) else {
                    return false;
                };
                let Some(slot) = r.pick() else { return false };
                let Some(tex) = r.textures.get(slot) else {
                    return false;
                };
                if scratch.len() != need {
                    scratch.resize(need, 0);
                }
                for y in 0..h {
                    let src_y = h - 1 - y;
                    // SAFETY: `src_y` and `y` are in `0..h`; `scratch` holds `need` bytes.
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            bits.add(src_y * pitch),
                            scratch.as_mut_ptr().add(y * row),
                            row,
                        );
                    }
                }
                // SAFETY: `scratch` holds `h` rows of `row` bytes matching `tex`.
                unsafe {
                    r.ctx
                        .update_subresource(tex, 0, scratch.as_ptr().cast(), row_u32, 0);
                }
                r.finish(slot);
                true
            }
            Target::None => false,
        }
    }
}

const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";

fn format_token_hex(bytes: &[u8]) -> [u8; 8] {
    let mut out = [0u8; 8];
    for ([hi, lo], &b) in out
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .zip(bytes.iter().take(4))
    {
        *hi = HEX_LOWER.get(usize::from(b >> 4)).copied().unwrap_or(b'0');
        *lo = HEX_LOWER
            .get(usize::from(b & 0x0F))
            .copied()
            .unwrap_or(b'0');
    }
    out
}

/// Validates that `pitch` covers a full row of `kind` and fits in a D3D11 `u32` row pitch.
fn valid_texture_pitch(kind: Kind, pitch: usize) -> Option<u32> {
    let bpp = bytes_per_pixel(kind.format)?;
    let row = (kind.width as usize).checked_mul(bpp as usize)?;
    if row == 0 || pitch < row {
        return None;
    }
    u32::try_from(pitch).ok()
}

impl Drop for CpuFrames {
    fn drop(&mut self) {
        if let Target::File(f) = std::mem::replace(&mut self.target, Target::None) {
            retire(f);
        }
        self.target = Target::None;
    }
}

#[cfg(test)]
impl CpuFrames {
    /// Slot `slot`'s shared texture, when the frames go to textures.
    pub fn texture_handle(&self, slot: usize) -> Option<HANDLE> {
        match &self.target {
            Target::Textures(r) => Some(r.handle(slot)),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_token_hex_matches_lowercase_hex_across_all_bytes() {
        for start in (0..=u8::MAX).step_by(4) {
            let chunk = [
                start,
                start.wrapping_add(1),
                start.wrapping_add(2),
                start.wrapping_add(3),
            ];
            let expected: String = chunk.iter().map(|b| format!("{b:02x}")).collect();
            let got = format_token_hex(&chunk);
            assert_eq!(std::str::from_utf8(&got), Ok(expected.as_str()));
        }
        let sample = format_token_hex(&[0x00, 0x1a, 0xbc, 0xef]);
        assert_eq!(&sample, b"001abcef");
    }

    #[test]
    fn valid_texture_pitch_rejects_short_zero_unknown_and_oversized_pitches() {
        let kind = Kind {
            width: 1280,
            height: 720,
            format: 87, // DXGI_FORMAT_B8G8R8A8_UNORM (4 bpp)
            color_space: 0,
        };
        assert_eq!(valid_texture_pitch(kind, 1280 * 4), Some(5120));
        assert_eq!(valid_texture_pitch(kind, 1280 * 4 + 256), Some(5376));
        assert_eq!(valid_texture_pitch(kind, 1280 * 4 - 1), None);
        assert_eq!(valid_texture_pitch(kind, 0), None);
        #[cfg(target_pointer_width = "64")]
        assert_eq!(valid_texture_pitch(kind, (u32::MAX as usize) + 1), None);

        let zero_w = Kind { width: 0, ..kind };
        assert_eq!(valid_texture_pitch(zero_w, 64), None);

        let unknown_fmt = Kind {
            format: 9999,
            ..kind
        };
        assert_eq!(valid_texture_pitch(unknown_fmt, 5120), None);
    }
}
