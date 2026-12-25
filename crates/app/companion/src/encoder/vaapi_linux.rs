//! Linux / SteamOS hardware video encoder probe via dynamic `libva.so.2` / `libva-drm.so.2`.
//!
//! Loads VA-API dynamically with `dlopen` (zero link-time dependency) and probes
//! `/dev/dri/renderD128` for AMD RDNA2/RDNA3 VCN or Intel QuickSync H.264 encode support,
//! failing open cleanly to the universal `DirtyTileEncoder` when unavailable (e.g.
//! headless Lavapipe CI).

#![cfg(target_os = "linux")]

use std::ffi::{CStr, c_void};
use std::os::fd::IntoRawFd;

const VA_PROFILE_H264_CONSTRAINED_BASELINE: i32 = 13;
const VA_PROFILE_H264_MAIN: i32 = 6;
const VA_ENTRYPOINT_ENC_SLICE: i32 = 6;
const VA_ENTRYPOINT_ENC_SLICE_LP: i32 = 8;

/// Probes whether this Linux/SteamOS device exposes a VA-API hardware H.264 encoder.
pub fn probe_available_name() -> Option<&'static str> {
    let va_lib = dlopen_first(&[c"libva.so.2", c"libva.so"])?;
    let drm_lib = dlopen_first(&[c"libva-drm.so.2", c"libva-drm.so"]);
    let Some(drm_lib) = drm_lib else {
        // SAFETY: `va_lib` was opened with `dlopen` above.
        unsafe { libc::dlclose(va_lib) };
        return None;
    };

    type FnGetDisplayDrm = unsafe extern "C" fn(i32) -> *mut c_void;
    type FnInitialize = unsafe extern "C" fn(*mut c_void, *mut i32, *mut i32) -> i32;
    type FnTerminate = unsafe extern "C" fn(*mut c_void) -> i32;
    type FnQueryEntrypoints = unsafe extern "C" fn(*mut c_void, i32, *mut i32, *mut i32) -> i32;

    let res = (|| -> Option<&'static str> {
        let get_display: FnGetDisplayDrm = dlsym_fn(drm_lib, c"vaGetDisplayDRM")?;
        let init: FnInitialize = dlsym_fn(va_lib, c"vaInitialize")?;
        let term: FnTerminate = dlsym_fn(va_lib, c"vaTerminate")?;
        let query_ep: FnQueryEntrypoints = dlsym_fn(va_lib, c"vaQueryConfigEntrypoints")?;

        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/dri/renderD128")
            .ok()?;
        let fd = file.into_raw_fd();
        // SAFETY: `fd` is a valid DRM render node descriptor; closed before returning.
        let dpy = unsafe { get_display(fd) };
        if dpy.is_null() {
            // SAFETY: `fd` is owned exclusively here.
            unsafe { libc::close(fd) };
            return None;
        }
        let (mut major, mut minor) = (0i32, 0i32);
        // SAFETY: `dpy` is valid and `major`/`minor` are initialized stack locals.
        let ok = unsafe { init(dpy, &mut major, &mut minor) } == 0;
        let mut found = None;
        if ok {
            let mut eps = [0i32; 16];
            let mut num = 0i32;
            for prof in [VA_PROFILE_H264_CONSTRAINED_BASELINE, VA_PROFILE_H264_MAIN] {
                // SAFETY: `eps` has room for 16 entrypoints and `num` is an initialized out-param.
                if unsafe { query_ep(dpy, prof, eps.as_mut_ptr(), &mut num) } == 0 {
                    let slice = &eps[..(num.clamp(0, 16) as usize)];
                    if slice.contains(&VA_ENTRYPOINT_ENC_SLICE_LP) {
                        found = Some("VA-API H.264 LP");
                        break;
                    }
                    if slice.contains(&VA_ENTRYPOINT_ENC_SLICE) {
                        found = Some("VA-API H.264");
                        break;
                    }
                }
            }
            // SAFETY: `dpy` was successfully initialized by `vaInitialize`.
            unsafe { term(dpy) };
        }
        // SAFETY: `fd` is closed once after `vaTerminate`.
        unsafe { libc::close(fd) };
        found
    })();

    // SAFETY: Both libraries were opened with `dlopen` above.
    unsafe {
        libc::dlclose(drm_lib);
        libc::dlclose(va_lib);
    }
    res
}

fn dlopen_first(names: &[&CStr]) -> Option<*mut c_void> {
    for name in names {
        // SAFETY: `name` is a valid NUL-terminated library soname.
        let h = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
        if !h.is_null() {
            return Some(h);
        }
    }
    None
}

fn dlsym_fn<T: Copy>(lib: *mut c_void, name: &CStr) -> Option<T> {
    // SAFETY: `lib` is a live `dlopen` handle and `name` is a valid NUL-terminated symbol name.
    let sym = unsafe { libc::dlsym(lib, name.as_ptr()) };
    if sym.is_null() {
        return None;
    }
    // SAFETY: Caller specifies the exact C function pointer signature `T` matching `name`.
    Some(unsafe { std::mem::transmute_copy(&sym) })
}
