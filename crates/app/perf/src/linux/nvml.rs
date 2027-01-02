//! Optional in-process NVIDIA NVML loader on Linux (via `dlopen`, zero subprocesses).

use std::collections::HashMap;

use crate::GpuSystemSample;

pub(super) struct NvmlHandle {
    lib: *mut libc::c_void,
    dev: *mut libc::c_void,
    get_name: Option<unsafe extern "C" fn(*mut libc::c_void, *mut libc::c_char, u32) -> i32>,
    get_util: Option<unsafe extern "C" fn(*mut libc::c_void, *mut NvmlUtilization) -> i32>,
    get_mem: Option<unsafe extern "C" fn(*mut libc::c_void, *mut NvmlMemory) -> i32>,
    get_temp: Option<unsafe extern "C" fn(*mut libc::c_void, u32, *mut u32) -> i32>,
    get_power: Option<unsafe extern "C" fn(*mut libc::c_void, *mut u32) -> i32>,
    get_gfx_procs:
        Option<unsafe extern "C" fn(*mut libc::c_void, *mut u32, *mut NvmlProcessInfo) -> i32>,
    shutdown: Option<unsafe extern "C" fn() -> i32>,
}

#[repr(C)]
struct NvmlUtilization {
    gpu: u32,
    memory: u32,
}

#[repr(C)]
struct NvmlMemory {
    total: u64,
    free: u64,
    used: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct NvmlProcessInfo {
    pub(super) pid: u32,
    pub(super) used_gpu_memory: u64,
    pub(super) gpu_instance_id: u32,
    pub(super) compute_instance_id: u32,
}

impl NvmlHandle {
    pub(super) fn open() -> Option<Self> {
        // SAFETY: `libnvidia-ml.so.1` is a valid NUL-terminated static C string literal.
        let lib = unsafe {
            libc::dlopen(
                c"libnvidia-ml.so.1".as_ptr(),
                libc::RTLD_LAZY | libc::RTLD_LOCAL,
            )
        };
        if lib.is_null() {
            return None;
        }
        let sym = |name: &std::ffi::CStr| -> Option<*mut libc::c_void> {
            // SAFETY: `lib` is a live handle returned by `dlopen` and `name` is NUL-terminated.
            let p = unsafe { libc::dlsym(lib, name.as_ptr()) };
            (!p.is_null()).then_some(p)
        };
        let Some(init_p) = sym(c"nvmlInit_v2").or_else(|| sym(c"nvmlInit")) else {
            // SAFETY: `lib` is a valid handle from `dlopen` and is not used after closing.
            unsafe { libc::dlclose(lib) };
            return None;
        };
        // SAFETY: `nvmlInit_v2`/`nvmlInit` has C ABI `fn() -> i32`.
        let init: unsafe extern "C" fn() -> i32 = unsafe { std::mem::transmute(init_p) };
        // SAFETY: `init` is the resolved NVML initializer taking no arguments.
        let init_rc = unsafe { init() };
        if init_rc != 0 {
            // SAFETY: `lib` is a valid handle from `dlopen` and is not used after closing.
            unsafe { libc::dlclose(lib) };
            return None;
        }
        let shutdown_p = sym(c"nvmlShutdown");
        let close_nvml = |lib: *mut libc::c_void, sh: Option<*mut libc::c_void>| {
            if let Some(sh) = sh {
                // SAFETY: `nvmlShutdown` has C ABI `fn() -> i32`.
                let f: unsafe extern "C" fn() -> i32 = unsafe { std::mem::transmute(sh) };
                // SAFETY: NVML was initialized above; shutting it down before `dlclose`.
                unsafe { f() };
            }
            // SAFETY: `lib` is a valid handle from `dlopen` and is not used after closing.
            unsafe { libc::dlclose(lib) };
        };
        let Some(get_dev_p) =
            sym(c"nvmlDeviceGetHandleByIndex_v2").or_else(|| sym(c"nvmlDeviceGetHandleByIndex"))
        else {
            close_nvml(lib, shutdown_p);
            return None;
        };
        // SAFETY: `nvmlDeviceGetHandleByIndex[_v2]` has C ABI `fn(u32, *mut nvmlDevice_t) -> i32`.
        let get_dev: unsafe extern "C" fn(u32, *mut *mut libc::c_void) -> i32 =
            unsafe { std::mem::transmute(get_dev_p) };
        let mut dev = std::ptr::null_mut();
        // SAFETY: `dev` is a valid writable out-pointer and NVML is initialized.
        let dev_rc = unsafe { get_dev(0, &mut dev) };
        if dev_rc != 0 || dev.is_null() {
            close_nvml(lib, shutdown_p);
            return None;
        }
        let get_name = sym(c"nvmlDeviceGetName").map(|p| {
            // SAFETY: `nvmlDeviceGetName` has C ABI `fn(nvmlDevice_t, *mut c_char, u32) -> i32`.
            unsafe {
                std::mem::transmute::<
                    *mut libc::c_void,
                    unsafe extern "C" fn(*mut libc::c_void, *mut libc::c_char, u32) -> i32,
                >(p)
            }
        });
        let get_util = sym(c"nvmlDeviceGetUtilizationRates").map(|p| {
            // SAFETY: `nvmlDeviceGetUtilizationRates` matches the `NvmlUtilization` ABI.
            unsafe {
                std::mem::transmute::<
                    *mut libc::c_void,
                    unsafe extern "C" fn(*mut libc::c_void, *mut NvmlUtilization) -> i32,
                >(p)
            }
        });
        let get_mem = sym(c"nvmlDeviceGetMemoryInfo").map(|p| {
            // SAFETY: `nvmlDeviceGetMemoryInfo` matches the `NvmlMemory` ABI.
            unsafe {
                std::mem::transmute::<
                    *mut libc::c_void,
                    unsafe extern "C" fn(*mut libc::c_void, *mut NvmlMemory) -> i32,
                >(p)
            }
        });
        let get_temp = sym(c"nvmlDeviceGetTemperature").map(|p| {
            // SAFETY: `nvmlDeviceGetTemperature` has C ABI `fn(nvmlDevice_t, u32, *mut u32) -> i32`.
            unsafe {
                std::mem::transmute::<
                    *mut libc::c_void,
                    unsafe extern "C" fn(*mut libc::c_void, u32, *mut u32) -> i32,
                >(p)
            }
        });
        let get_power = sym(c"nvmlDeviceGetPowerUsage").map(|p| {
            // SAFETY: `nvmlDeviceGetPowerUsage` has C ABI `fn(nvmlDevice_t, *mut u32) -> i32`.
            unsafe {
                std::mem::transmute::<
                    *mut libc::c_void,
                    unsafe extern "C" fn(*mut libc::c_void, *mut u32) -> i32,
                >(p)
            }
        });
        let get_gfx_procs = sym(c"nvmlDeviceGetGraphicsRunningProcesses_v3")
            .or_else(|| sym(c"nvmlDeviceGetGraphicsRunningProcesses_v2"))
            .map(|p| {
                // SAFETY: `nvmlDeviceGetGraphicsRunningProcesses_v{2,3}` matches `NvmlProcessInfo` ABI.
                unsafe {
                    std::mem::transmute::<
                        *mut libc::c_void,
                        unsafe extern "C" fn(
                            *mut libc::c_void,
                            *mut u32,
                            *mut NvmlProcessInfo,
                        ) -> i32,
                    >(p)
                }
            });
        let shutdown = shutdown_p.map(|p| {
            // SAFETY: `nvmlShutdown` has C ABI `fn() -> i32`.
            unsafe { std::mem::transmute::<*mut libc::c_void, unsafe extern "C" fn() -> i32>(p) }
        });
        Some(Self {
            lib,
            dev,
            get_name,
            get_util,
            get_mem,
            get_temp,
            get_power,
            get_gfx_procs,
            shutdown,
        })
    }

    pub(super) fn fill_system(&self, out: &mut GpuSystemSample) {
        if out.gpu_name.is_empty()
            && let Some(f) = self.get_name
        {
            let mut buf = [0u8; 96];
            // SAFETY: `self.dev` is valid while `self.lib` is open and `buf` has exact length passed.
            let rc = unsafe { f(self.dev, buf.as_mut_ptr().cast(), buf.len() as u32) };
            if rc == 0 {
                let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
                if let Some(slice) = buf.get(..len) {
                    out.gpu_name = String::from_utf8_lossy(slice).trim().to_string();
                }
            }
        }
        if out.gpu_pct.is_none()
            && let Some(f) = self.get_util
        {
            let mut u = NvmlUtilization { gpu: 0, memory: 0 };
            // SAFETY: `self.dev` is valid and `u` is a writable `NvmlUtilization` struct.
            let rc = unsafe { f(self.dev, &mut u) };
            if rc == 0 {
                out.gpu_pct = Some((u.gpu as f32).clamp(0.0, 100.0));
            }
        }
        if out.vram_budget_mib == 0
            && let Some(f) = self.get_mem
        {
            let mut m = NvmlMemory {
                total: 0,
                free: 0,
                used: 0,
            };
            // SAFETY: `self.dev` is valid and `m` is a writable `NvmlMemory` struct.
            let rc = unsafe { f(self.dev, &mut m) };
            if rc == 0 && m.total > 0 {
                out.vram_used_mib = u32::try_from(m.used / (1024 * 1024)).unwrap_or(u32::MAX);
                out.vram_budget_mib = u32::try_from(m.total / (1024 * 1024)).unwrap_or(u32::MAX);
            }
        }
        if out.gpu_temp_c.is_none()
            && let Some(f) = self.get_temp
        {
            let mut t = 0u32;
            // SAFETY: `self.dev` is valid and `t` is a writable out-pointer.
            let rc = unsafe { f(self.dev, 0, &mut t) };
            if rc == 0 && (10..=130).contains(&t) {
                out.gpu_temp_c = Some(t as f32);
            }
        }
        if out.gpu_power_w.is_none()
            && let Some(f) = self.get_power
        {
            let mut mw = 0u32;
            // SAFETY: `self.dev` is valid and `mw` is a writable out-pointer.
            let rc = unsafe { f(self.dev, &mut mw) };
            if rc == 0 && mw > 0 {
                out.gpu_power_w = Some(mw as f32 / 1000.0);
            }
        }
    }

    pub(super) fn query_process_vram(&self, targets: &[u32]) -> HashMap<u32, u64> {
        let Some(f) = self.get_gfx_procs else {
            return HashMap::new();
        };
        collect_nvml_process_vram(targets, |count, ptr| {
            // SAFETY: `self.dev` is valid and `collect_nvml_process_vram` passes a buffer of `*count` items.
            unsafe { f(self.dev, count, ptr) }
        })
    }
}

pub(super) const NVML_ERROR_INSUFFICIENT_SIZE: i32 = 7;
const NVML_MAX_PROCESSES: usize = 512;

pub(super) fn collect_nvml_process_vram(
    targets: &[u32],
    mut query: impl FnMut(&mut u32, *mut NvmlProcessInfo) -> i32,
) -> HashMap<u32, u64> {
    let mut map = HashMap::new();
    if targets.is_empty() {
        return map;
    }
    let record = |map: &mut HashMap<u32, u64>, buf: &[NvmlProcessInfo], count: u32| {
        for info in buf.iter().take(count as usize) {
            if info.pid != 0 && info.used_gpu_memory != u64::MAX && targets.contains(&info.pid) {
                map.insert(info.pid, info.used_gpu_memory);
            }
        }
    };
    let mut count = 64u32;
    let mut stack_buf = [NvmlProcessInfo::default(); 64];
    let rc = query(&mut count, stack_buf.as_mut_ptr());
    if rc == 0 {
        record(&mut map, &stack_buf, count);
        return map;
    }
    if rc == NVML_ERROR_INSUFFICIENT_SIZE && count as usize > stack_buf.len() {
        let cap = (count as usize).saturating_add(8).min(NVML_MAX_PROCESSES);
        let mut heap_buf = vec![NvmlProcessInfo::default(); cap];
        let mut retry_count = cap as u32;
        if query(&mut retry_count, heap_buf.as_mut_ptr()) == 0 {
            record(&mut map, &heap_buf, retry_count);
        }
    }
    map
}

impl Drop for NvmlHandle {
    fn drop(&mut self) {
        if let Some(sh) = self.shutdown {
            // SAFETY: NVML was initialized in `NvmlHandle::open` and `self.lib` is still loaded.
            unsafe { sh() };
        }
        // SAFETY: `self.lib` is a valid handle from `dlopen`, closed exactly once on drop.
        unsafe { libc::dlclose(self.lib) };
    }
}
