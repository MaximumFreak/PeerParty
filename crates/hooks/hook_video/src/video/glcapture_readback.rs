//! Pixel-mode OpenGL back-buffer readback (async PBO + fence on OpenGL 3.2+, with
//! synchronous `glReadPixels` fallback for OpenGL 1.1 / software GDI drivers).

use std::ffi::CStr;

use super::super::super::capture::Kind;
use super::super::super::pixels::CpuFrames;
use super::super::com;
use crate::log;

const READ_FRAMEBUFFER: u32 = 0x8CA8;
const READ_FRAMEBUFFER_BINDING: u32 = 0x8CAA;
const READ_BUFFER: u32 = 0x0C02;
const BACK: u32 = 0x0405;
const PIXEL_PACK_BUFFER: u32 = 0x88EB;
const PIXEL_PACK_BUFFER_BINDING: u32 = 0x88ED;
const PACK_SWAP_BYTES: u32 = 0x0D00;
const PACK_ROW_LENGTH: u32 = 0x0D02;
const PACK_SKIP_ROWS: u32 = 0x0D03;
const PACK_SKIP_PIXELS: u32 = 0x0D04;
const PACK_ALIGNMENT: u32 = 0x0D05;
const STREAM_READ: u32 = 0x88E1;
const MAP_READ_BIT: u32 = 0x0001;
const SYNC_GPU_COMMANDS_COMPLETE: u32 = 0x9117;
const ALREADY_SIGNALED: u32 = 0x911A;
const CONDITION_SATISFIED: u32 = 0x911C;
const WAIT_FAILED: u32 = 0x911D;
const GL_BGRA: u32 = 0x80E1;
const GL_RGBA: u32 = 0x1908;
const GL_UNSIGNED_BYTE: u32 = 0x1401;
const GL_NO_ERROR: u32 = 0;
const GL_INVALID_ENUM: u32 = 0x0500;

struct CoreReadFns {
    read_pixels: unsafe extern "system" fn(i32, i32, i32, i32, u32, u32, usize),
    read_buffer: unsafe extern "system" fn(u32),
    get_integer: unsafe extern "system" fn(u32, *mut i32),
    pixel_storei: unsafe extern "system" fn(u32, i32),
    flush: unsafe extern "system" fn(),
    get_error: unsafe extern "system" fn() -> u32,
}

struct AsyncPboFns {
    gen_buffers: unsafe extern "system" fn(i32, *mut u32),
    delete_buffers: unsafe extern "system" fn(i32, *const u32),
    bind_buffer: unsafe extern "system" fn(u32, u32),
    buffer_data: unsafe extern "system" fn(u32, isize, usize, u32),
    map_range: unsafe extern "system" fn(u32, isize, isize, u32) -> *const u8,
    unmap: unsafe extern "system" fn(u32) -> u8,
    fence: unsafe extern "system" fn(u32, u32) -> usize,
    client_wait: unsafe extern "system" fn(usize, u32, u64) -> u32,
    delete_sync: unsafe extern "system" fn(usize),
    bind_framebuffer: unsafe extern "system" fn(u32, u32),
}

fn core_read_fns() -> Option<CoreReadFns> {
    let m = com::module("opengl32.dll");
    macro_rules! x {
        ($n:literal, $ty:ty) => {
            // SAFETY: `com::proc` resolves the named OpenGL core export from `opengl32.dll`
            // whose ABI matches the corresponding field signature in `CoreReadFns`.
            unsafe { std::mem::transmute::<usize, $ty>(com::proc(m, $n)?) }
        };
    }
    Some(CoreReadFns {
        read_pixels: x!(
            c"glReadPixels",
            unsafe extern "system" fn(i32, i32, i32, i32, u32, u32, usize)
        ),
        read_buffer: x!(c"glReadBuffer", unsafe extern "system" fn(u32)),
        get_integer: x!(c"glGetIntegerv", unsafe extern "system" fn(u32, *mut i32)),
        pixel_storei: x!(c"glPixelStorei", unsafe extern "system" fn(u32, i32)),
        flush: x!(c"glFlush", unsafe extern "system" fn()),
        get_error: x!(c"glGetError", unsafe extern "system" fn() -> u32),
    })
}

fn async_pbo_fns() -> Option<AsyncPboFns> {
    let m = com::module("opengl32.dll");
    type GetProc = unsafe extern "system" fn(*const u8) -> usize;
    // SAFETY: `wglGetProcAddress` has signature `extern "system" fn(*const c_char) -> PROC`.
    let get: GetProc =
        unsafe { std::mem::transmute::<usize, GetProc>(com::proc(m, c"wglGetProcAddress")?) };
    let ext = |n: &CStr| {
        // SAFETY: `n` is a valid NUL-terminated C string passed to `wglGetProcAddress`.
        let p = unsafe { get(n.as_ptr().cast()) };
        (p > 3 && p != usize::MAX).then_some(p)
    };
    macro_rules! e {
        ($n:literal, $ty:ty) => {
            // SAFETY: `ext` verified a valid non-sentinel OpenGL extension function pointer
            // matching the corresponding field signature in `AsyncPboFns`.
            unsafe { std::mem::transmute::<usize, $ty>(ext($n)?) }
        };
    }
    Some(AsyncPboFns {
        gen_buffers: e!(c"glGenBuffers", unsafe extern "system" fn(i32, *mut u32)),
        delete_buffers: e!(
            c"glDeleteBuffers",
            unsafe extern "system" fn(i32, *const u32)
        ),
        bind_buffer: e!(c"glBindBuffer", unsafe extern "system" fn(u32, u32)),
        buffer_data: e!(
            c"glBufferData",
            unsafe extern "system" fn(u32, isize, usize, u32)
        ),
        map_range: e!(
            c"glMapBufferRange",
            unsafe extern "system" fn(u32, isize, isize, u32) -> *const u8
        ),
        unmap: e!(c"glUnmapBuffer", unsafe extern "system" fn(u32) -> u8),
        fence: e!(c"glFenceSync", unsafe extern "system" fn(u32, u32) -> usize),
        client_wait: e!(
            c"glClientWaitSync",
            unsafe extern "system" fn(usize, u32, u64) -> u32
        ),
        delete_sync: e!(c"glDeleteSync", unsafe extern "system" fn(usize)),
        bind_framebuffer: e!(c"glBindFramebuffer", unsafe extern "system" fn(u32, u32)),
    })
}

fn optional_sync_fns() -> (
    Option<unsafe extern "system" fn(u32, u32)>,
    Option<unsafe extern "system" fn(u32, u32)>,
) {
    let m = com::module("opengl32.dll");
    type GetProc = unsafe extern "system" fn(*const u8) -> usize;
    let Some(get_raw) = com::proc(m, c"wglGetProcAddress") else {
        return (None, None);
    };
    // SAFETY: `wglGetProcAddress` has signature `extern "system" fn(*const c_char) -> PROC`.
    let get: GetProc = unsafe { std::mem::transmute::<usize, GetProc>(get_raw) };
    let ext = |n: &CStr| {
        // SAFETY: `n` is a valid NUL-terminated C string passed to `wglGetProcAddress`.
        let p = unsafe { get(n.as_ptr().cast()) };
        (p > 3 && p != usize::MAX).then_some(p)
    };
    let bind_buffer = ext(c"glBindBuffer").map(|p| {
        // SAFETY: `ext` returned a valid `glBindBuffer` entry point with signature `(u32, u32)`.
        unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(u32, u32)>(p) }
    });
    let bind_framebuffer = ext(c"glBindFramebuffer").map(|p| {
        // SAFETY: `ext` returned a valid `glBindFramebuffer` entry point with signature `(u32, u32)`.
        unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(u32, u32)>(p) }
    });
    (bind_buffer, bind_framebuffer)
}

fn swizzle_rgba_to_bgra(buf: &mut [u8]) {
    let (chunks, rem) = buf.as_chunks_mut::<8>();
    for pair in chunks {
        let v = u64::from_le_bytes(*pair);
        let swapped = (v & 0xFF00_FF00_FF00_FF00)
            | ((v & 0x00FF_0000_00FF_0000) >> 16)
            | ((v & 0x0000_00FF_0000_00FF) << 16);
        *pair = swapped.to_le_bytes();
    }
    for px in rem.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SyncFormat {
    Unprobed,
    Bgra,
    Rgba,
}

enum ReadbackBackend {
    /// OpenGL 3.2+ asynchronous pixel-pack buffers with sync fences.
    Async {
        pbo: AsyncPboFns,
        /// Per buffer: its name, its fence (0: free), the order it was read in.
        buffers: [(u32, usize, u64); 2],
        next: u64,
    },
    /// OpenGL 1.1–3.1 / software GDI synchronous `glReadPixels` fallback.
    Sync {
        scratch: Vec<u8>,
        format: SyncFormat,
        bind_buffer: Option<unsafe extern "system" fn(u32, u32)>,
        bind_framebuffer: Option<unsafe extern "system" fn(u32, u32)>,
    },
}

/// Pixel mode (`capture::pixels`) or drivers without `WGL_NV_DX_interop2`: each
/// `SwapBuffers`' back buffer is read back into two async pixel-pack buffers (OpenGL 3.2+)
/// or synchronously via `glReadPixels` (OpenGL 1.1 / software GDI) and handed to
/// `CpuFrames`, turned top row first.
pub struct GlReadback {
    core: CoreReadFns,
    backend: ReadbackBackend,
    size: (u32, u32),
    rows: Vec<u8>,
    frames: CpuFrames,
    /// Its context is gone or can't be made current: no GL call is made when it's dropped.
    gl_gone: bool,
}

// SAFETY: `GlReadback` is protected by `STATE.ctx` mutex and only invoked while the
// owning OpenGL context is current on the caller's thread; its raw GL handles are
// integers valid for that context.
unsafe impl Send for GlReadback {}

impl GlReadback {
    /// Made with the game's or PeerParty's context current. Uses async PBO + fence
    /// readback when OpenGL 3.2+ entry points exist, and falls back to synchronous
    /// OpenGL 1.1 `glReadPixels` otherwise (e.g., Windows' built-in software GDI driver).
    pub fn new() -> Option<GlReadback> {
        let Some(core) = core_read_fns() else {
            log!("video: OpenGL readback exports unavailable; no frames for the session");
            return None;
        };
        let backend = if let Some(pbo) = async_pbo_fns() {
            let mut names = [0u32; 2];
            // SAFETY: The OpenGL context is current and `names` has space for 2 buffer IDs.
            unsafe { (pbo.gen_buffers)(2, names.as_mut_ptr()) };
            ReadbackBackend::Async {
                pbo,
                buffers: [(names[0], 0, 0), (names[1], 0, 0)],
                next: 0,
            }
        } else {
            log!(
                "video: OpenGL driver lacks PBO/fence readback; using synchronous glReadPixels fallback"
            );
            let (bind_buffer, bind_framebuffer) = optional_sync_fns();
            ReadbackBackend::Sync {
                scratch: Vec::new(),
                format: SyncFormat::Unprobed,
                bind_buffer,
                bind_framebuffer,
            }
        };
        Some(GlReadback {
            core,
            backend,
            size: (0, 0),
            rows: Vec::new(),
            frames: CpuFrames::new(None, "opengl"),
            gl_gone: false,
        })
    }

    /// Lets go of it without a GL call (`GlCapture::abandon`).
    pub fn abandon(mut self) {
        self.gl_gone = true;
    }

    fn kind(&self) -> Kind {
        Kind {
            width: self.size.0,
            height: self.size.1,
            format: 87,
            color_space: 0,
        }
    }

    /// Hands over the reads the GPU finished, oldest first (async PBO backend only).
    fn collect(&mut self) {
        let kind = self.kind();
        let (w, h) = self.size;
        let row = w as usize * 4;
        let ReadbackBackend::Async { pbo, buffers, .. } = &mut self.backend else {
            return;
        };
        let core = &self.core;
        let order = if buffers[1].2 < buffers[0].2 {
            [1, 0]
        } else {
            [0, 1]
        };
        let busy = order.map(|i| buffers[i].1 != 0);
        let order = order
            .into_iter()
            .zip(busy)
            .filter_map(|(i, b)| b.then_some(i));
        for i in order {
            let (name, sync, _) = buffers[i];
            // SAFETY: `sync` is a live GLsync object owned by `buffers[i]` on the current context.
            let r = unsafe { (pbo.client_wait)(sync, 0, 0) };
            if r == WAIT_FAILED {
                // SAFETY: `sync` is valid and will not be used again after clearing `buffers[i].1`.
                unsafe { (pbo.delete_sync)(sync) };
                buffers[i].1 = 0;
                crate::log_throttled!(2, |n| log!(
                    "video: an OpenGL fence for a frame read back failed (call {n}); that frame is dropped"
                ));
                continue;
            }
            if r != ALREADY_SIGNALED && r != CONDITION_SATISFIED {
                break;
            }
            // SAFETY: `sync` is signaled and deleted exactly once here.
            unsafe { (pbo.delete_sync)(sync) };
            buffers[i].1 = 0;
            let Some(bytes) = row
                .checked_mul(h as usize)
                .filter(|&n| n <= isize::MAX as usize)
            else {
                continue;
            };
            let mut prev_pbo = 0i32;
            // SAFETY: The OpenGL context is current; `name` is allocated with `bytes` bytes,
            // and `p` is checked non-null before passing to `deliver_flipped`.
            unsafe {
                (core.get_integer)(PIXEL_PACK_BUFFER_BINDING, &mut prev_pbo);
                (pbo.bind_buffer)(PIXEL_PACK_BUFFER, name);
                let p = (pbo.map_range)(PIXEL_PACK_BUFFER, 0, bytes as isize, MAP_READ_BIT);
                if !p.is_null() {
                    // Flip rows directly into PixelFile (zero extra full-frame copy in pixel mode).
                    self.frames.deliver_flipped(kind, p, row, &mut self.rows);
                    (pbo.unmap)(PIXEL_PACK_BUFFER);
                }
                (pbo.bind_buffer)(PIXEL_PACK_BUFFER, prev_pbo.max(0) as u32);
            }
        }
    }

    fn capture_sync(&mut self, w: u32, h: u32, bytes: usize) {
        self.size = (w, h);
        let kind = self.kind();
        if !self.frames.wants(kind) {
            return;
        }
        let ReadbackBackend::Sync {
            scratch,
            format,
            bind_buffer,
            bind_framebuffer,
        } = &mut self.backend
        else {
            return;
        };
        let bind_buffer = *bind_buffer;
        let bind_framebuffer = *bind_framebuffer;
        if scratch.len() != bytes {
            scratch.resize(bytes, 0);
        }
        let core = &self.core;
        let mut prev_read_fbo = 0i32;
        let mut prev_pbo = 0i32;
        let mut prev_read_buf = -1i32;
        let mut prev_pack_swap = 0i32;
        let mut prev_pack_row = 0i32;
        let mut prev_pack_skip_rows = 0i32;
        let mut prev_pack_skip_px = 0i32;
        let mut prev_pack_align = 4i32;
        // SAFETY: The OpenGL context is current, `scratch` has `bytes` = `w * h * 4` bytes,
        // and all modified pack/read/FBO/PBO states are saved and restored before returning.
        unsafe {
            if let Some(bind_framebuffer) = bind_framebuffer {
                (core.get_integer)(READ_FRAMEBUFFER_BINDING, &mut prev_read_fbo);
                if prev_read_fbo != 0 {
                    bind_framebuffer(READ_FRAMEBUFFER, 0);
                }
            }
            if let Some(bind_buffer) = bind_buffer {
                (core.get_integer)(PIXEL_PACK_BUFFER_BINDING, &mut prev_pbo);
                if prev_pbo != 0 {
                    bind_buffer(PIXEL_PACK_BUFFER, 0);
                }
            }
            (core.get_integer)(PACK_SWAP_BYTES, &mut prev_pack_swap);
            (core.get_integer)(PACK_ROW_LENGTH, &mut prev_pack_row);
            (core.get_integer)(PACK_SKIP_ROWS, &mut prev_pack_skip_rows);
            (core.get_integer)(PACK_SKIP_PIXELS, &mut prev_pack_skip_px);
            (core.get_integer)(PACK_ALIGNMENT, &mut prev_pack_align);
            if prev_pack_swap != 0 {
                (core.pixel_storei)(PACK_SWAP_BYTES, 0);
            }
            if prev_pack_row != 0 {
                (core.pixel_storei)(PACK_ROW_LENGTH, 0);
            }
            if prev_pack_skip_rows != 0 {
                (core.pixel_storei)(PACK_SKIP_ROWS, 0);
            }
            if prev_pack_skip_px != 0 {
                (core.pixel_storei)(PACK_SKIP_PIXELS, 0);
            }
            if prev_pack_align != 4 {
                (core.pixel_storei)(PACK_ALIGNMENT, 4);
            }
            (core.get_integer)(READ_BUFFER, &mut prev_read_buf);
            if prev_read_buf != BACK as i32 {
                (core.read_buffer)(BACK);
            }
            if *format == SyncFormat::Unprobed {
                // Drain any pre-existing GL error once so the one-time GL_BGRA probe
                // cannot be fooled by an unrelated error from earlier game rendering.
                for _ in 0..16 {
                    if (core.get_error)() == GL_NO_ERROR {
                        break;
                    }
                }
                (core.read_pixels)(
                    0,
                    0,
                    w as i32,
                    h as i32,
                    GL_BGRA,
                    GL_UNSIGNED_BYTE,
                    scratch.as_mut_ptr() as usize,
                );
                if (core.get_error)() == GL_INVALID_ENUM {
                    *format = SyncFormat::Rgba;
                    (core.read_pixels)(
                        0,
                        0,
                        w as i32,
                        h as i32,
                        GL_RGBA,
                        GL_UNSIGNED_BYTE,
                        scratch.as_mut_ptr() as usize,
                    );
                } else {
                    *format = SyncFormat::Bgra;
                }
            } else {
                let fmt = if *format == SyncFormat::Rgba {
                    GL_RGBA
                } else {
                    GL_BGRA
                };
                (core.read_pixels)(
                    0,
                    0,
                    w as i32,
                    h as i32,
                    fmt,
                    GL_UNSIGNED_BYTE,
                    scratch.as_mut_ptr() as usize,
                );
            }
            if prev_pack_align != 4 {
                (core.pixel_storei)(PACK_ALIGNMENT, prev_pack_align);
            }
            if prev_pack_skip_px != 0 {
                (core.pixel_storei)(PACK_SKIP_PIXELS, prev_pack_skip_px);
            }
            if prev_pack_skip_rows != 0 {
                (core.pixel_storei)(PACK_SKIP_ROWS, prev_pack_skip_rows);
            }
            if prev_pack_row != 0 {
                (core.pixel_storei)(PACK_ROW_LENGTH, prev_pack_row);
            }
            if prev_pack_swap != 0 {
                (core.pixel_storei)(PACK_SWAP_BYTES, prev_pack_swap);
            }
            if prev_read_buf >= 0 && prev_read_buf != BACK as i32 {
                (core.read_buffer)(prev_read_buf as u32);
            }
            if let Some(bind_buffer) = bind_buffer
                && prev_pbo > 0
            {
                bind_buffer(PIXEL_PACK_BUFFER, prev_pbo as u32);
            }
            if let Some(bind_framebuffer) = bind_framebuffer
                && prev_read_fbo > 0
            {
                bind_framebuffer(READ_FRAMEBUFFER, prev_read_fbo as u32);
            }
        }
        if *format == SyncFormat::Rgba {
            swizzle_rgba_to_bgra(scratch);
        }
        let row = w as usize * 4;
        // SAFETY: `scratch` holds `h` rows of `row` bytes matching `kind`.
        unsafe {
            self.frames
                .deliver_flipped(kind, scratch.as_ptr(), row, &mut self.rows);
        }
    }

    /// Reads the back buffer (`w x h`) into a free buffer, preserving touched GL bindings
    /// so it can run directly in the game's active OpenGL context.
    pub fn capture(&mut self, w: u32, h: u32) {
        if w == 0 || h == 0 || w > i32::MAX as u32 || h > i32::MAX as u32 {
            return;
        }
        let Some(bytes) = (w as usize)
            .checked_mul(h as usize)
            .and_then(|n| n.checked_mul(4))
            .filter(|&n| n <= isize::MAX as usize)
        else {
            return;
        };
        if matches!(self.backend, ReadbackBackend::Sync { .. }) {
            self.capture_sync(w, h, bytes);
            return;
        }
        if self.size != (w, h)
            && let ReadbackBackend::Async { pbo, buffers, .. } = &mut self.backend
        {
            // Reads of the old size are let go.
            for b in buffers.iter_mut() {
                if b.1 != 0 {
                    // SAFETY: `b.1` is a valid GLsync handle owned by this readback instance.
                    unsafe { (pbo.delete_sync)(b.1) };
                    b.1 = 0;
                }
            }
            self.size = (w, h);
            let mut prev_pbo = 0i32;
            // SAFETY: The OpenGL context is current and `prev_pbo` is a valid out-pointer.
            unsafe { (self.core.get_integer)(PIXEL_PACK_BUFFER_BINDING, &mut prev_pbo) };
            for b in buffers.iter() {
                // SAFETY: `b.0` is a valid PBO ID allocated in `GlReadback::new`, and `bytes <= isize::MAX`.
                unsafe {
                    (pbo.bind_buffer)(PIXEL_PACK_BUFFER, b.0);
                    (pbo.buffer_data)(PIXEL_PACK_BUFFER, bytes as isize, 0, STREAM_READ);
                }
            }
            // SAFETY: Restores the previously bound pixel pack buffer.
            unsafe { (pbo.bind_buffer)(PIXEL_PACK_BUFFER, prev_pbo.max(0) as u32) };
        }
        self.collect();
        let kind = self.kind();
        let ReadbackBackend::Async { pbo, buffers, next } = &mut self.backend else {
            return;
        };
        let Some(i) = (0..2).find(|&i| buffers[i].1 == 0) else {
            return;
        };
        if !self.frames.wants(kind) {
            return;
        }
        let core = &self.core;
        let mut prev_read_fbo = 0i32;
        let mut prev_read_buf = -1i32;
        let mut prev_pbo = 0i32;
        let mut prev_pack_swap = 0i32;
        let mut prev_pack_row = 0i32;
        let mut prev_pack_skip_rows = 0i32;
        let mut prev_pack_skip_px = 0i32;
        let mut prev_pack_align = 4i32;
        // SAFETY: The OpenGL context is current, `buffers[i].0` is allocated with `bytes`
        // bytes, and all touched pack/read/FBO/PBO states are saved and restored before returning.
        unsafe {
            (core.get_integer)(READ_FRAMEBUFFER_BINDING, &mut prev_read_fbo);
            (core.get_integer)(PIXEL_PACK_BUFFER_BINDING, &mut prev_pbo);
            (core.get_integer)(PACK_SWAP_BYTES, &mut prev_pack_swap);
            (core.get_integer)(PACK_ROW_LENGTH, &mut prev_pack_row);
            (core.get_integer)(PACK_SKIP_ROWS, &mut prev_pack_skip_rows);
            (core.get_integer)(PACK_SKIP_PIXELS, &mut prev_pack_skip_px);
            (core.get_integer)(PACK_ALIGNMENT, &mut prev_pack_align);
            if prev_pack_swap != 0 {
                (core.pixel_storei)(PACK_SWAP_BYTES, 0);
            }
            if prev_pack_row != 0 {
                (core.pixel_storei)(PACK_ROW_LENGTH, 0);
            }
            if prev_pack_skip_rows != 0 {
                (core.pixel_storei)(PACK_SKIP_ROWS, 0);
            }
            if prev_pack_skip_px != 0 {
                (core.pixel_storei)(PACK_SKIP_PIXELS, 0);
            }
            if prev_pack_align != 4 {
                (core.pixel_storei)(PACK_ALIGNMENT, 4);
            }
            if prev_read_fbo != 0 {
                (pbo.bind_framebuffer)(READ_FRAMEBUFFER, 0);
            }
            (core.get_integer)(READ_BUFFER, &mut prev_read_buf);
            if prev_read_buf != BACK as i32 {
                (core.read_buffer)(BACK);
            }
            (pbo.bind_buffer)(PIXEL_PACK_BUFFER, buffers[i].0);
            (core.read_pixels)(0, 0, w as i32, h as i32, GL_BGRA, GL_UNSIGNED_BYTE, 0);
            (pbo.bind_buffer)(PIXEL_PACK_BUFFER, prev_pbo.max(0) as u32);
            if prev_pack_align != 4 {
                (core.pixel_storei)(PACK_ALIGNMENT, prev_pack_align);
            }
            if prev_pack_skip_px != 0 {
                (core.pixel_storei)(PACK_SKIP_PIXELS, prev_pack_skip_px);
            }
            if prev_pack_skip_rows != 0 {
                (core.pixel_storei)(PACK_SKIP_ROWS, prev_pack_skip_rows);
            }
            if prev_pack_row != 0 {
                (core.pixel_storei)(PACK_ROW_LENGTH, prev_pack_row);
            }
            if prev_pack_swap != 0 {
                (core.pixel_storei)(PACK_SWAP_BYTES, prev_pack_swap);
            }
            if prev_read_buf >= 0 && prev_read_buf != BACK as i32 {
                (core.read_buffer)(prev_read_buf as u32);
            }
            if prev_read_fbo != 0 {
                (pbo.bind_framebuffer)(READ_FRAMEBUFFER, prev_read_fbo.max(0) as u32);
            }
            let sync = (pbo.fence)(SYNC_GPU_COMMANDS_COMPLETE, 0);
            (core.flush)();
            *next += 1;
            buffers[i] = (buffers[i].0, sync, *next);
        }
    }
}

impl Drop for GlReadback {
    fn drop(&mut self) {
        if self.gl_gone {
            return;
        }
        if let ReadbackBackend::Async { pbo, buffers, .. } = &self.backend {
            for b in buffers {
                // SAFETY: `!self.gl_gone` guarantees the owning context is still alive to
                // release its sync and PBO handles.
                unsafe {
                    if b.1 != 0 {
                        (pbo.delete_sync)(b.1);
                    }
                    (pbo.delete_buffers)(1, &b.0);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::swizzle_rgba_to_bgra;

    fn naive_swizzle(buf: &mut [u8]) {
        for px in buf.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
    }

    #[test]
    fn swizzle_empty() {
        let mut buf: [u8; 0] = [];
        swizzle_rgba_to_bgra(&mut buf);
        assert!(buf.is_empty());
    }

    #[test]
    fn swizzle_single_pixel() {
        let mut buf = [0x11, 0x22, 0x33, 0x44];
        swizzle_rgba_to_bgra(&mut buf);
        assert_eq!(buf, [0x33, 0x22, 0x11, 0x44]);
    }

    #[test]
    fn swizzle_odd_pixel_count() {
        let mut buf = [
            0x01, 0x02, 0x03, 0x04, // pixel 0
            0x11, 0x12, 0x13, 0x14, // pixel 1
            0x21, 0x22, 0x23, 0x24, // pixel 2
        ];
        swizzle_rgba_to_bgra(&mut buf);
        assert_eq!(
            buf,
            [
                0x03, 0x02, 0x01, 0x04, //
                0x13, 0x12, 0x11, 0x14, //
                0x23, 0x22, 0x21, 0x24, //
            ]
        );
    }

    #[test]
    fn swizzle_even_pixel_count() {
        let mut buf = [
            0x00, 0x55, 0xFF, 0xAA, // pixel 0
            0x10, 0x20, 0x30, 0x40, // pixel 1
            0xA1, 0xB2, 0xC3, 0xD4, // pixel 2
            0xFE, 0xDC, 0xBA, 0x98, // pixel 3
        ];
        swizzle_rgba_to_bgra(&mut buf);
        assert_eq!(
            buf,
            [
                0xFF, 0x55, 0x00, 0xAA, //
                0x30, 0x20, 0x10, 0x40, //
                0xC3, 0xB2, 0xA1, 0xD4, //
                0xBA, 0xDC, 0xFE, 0x98, //
            ]
        );
    }

    #[test]
    fn swizzle_trailing_partial_bytes_untouched() {
        let mut one = [0xAA];
        swizzle_rgba_to_bgra(&mut one);
        assert_eq!(one, [0xAA]);

        let mut three = [0xAA, 0xBB, 0xCC];
        swizzle_rgba_to_bgra(&mut three);
        assert_eq!(three, [0xAA, 0xBB, 0xCC]);

        let mut five = [0x01, 0x02, 0x03, 0x04, 0xEE];
        swizzle_rgba_to_bgra(&mut five);
        assert_eq!(five, [0x03, 0x02, 0x01, 0x04, 0xEE]);

        let mut eleven = [
            0x01, 0x02, 0x03, 0x04, // pixel 0
            0x11, 0x12, 0x13, 0x14, // pixel 1
            0xDE, 0xAD, 0xBE, // trailing 3 bytes
        ];
        swizzle_rgba_to_bgra(&mut eleven);
        assert_eq!(
            eleven,
            [
                0x03, 0x02, 0x01, 0x04, //
                0x13, 0x12, 0x11, 0x14, //
                0xDE, 0xAD, 0xBE, //
            ]
        );
    }

    #[test]
    fn swizzle_matches_naive_across_pattern_and_lengths() {
        let mut base: Vec<u8> = (0u8..=u8::MAX).chain([0x00, 0xFF, 0x7F]).collect();
        // Ensure explicit 0x00 and 0xFF corners in pixel channels.
        base[0..8].copy_from_slice(&[0x00, 0xFF, 0xFF, 0x00, 0xFF, 0x00, 0x00, 0xFF]);

        for len in 0..=base.len() {
            let mut got = base[..len].to_vec();
            let mut expected = base[..len].to_vec();
            swizzle_rgba_to_bgra(&mut got);
            naive_swizzle(&mut expected);
            assert_eq!(got, expected, "mismatch at len={len}");
        }
    }
}
