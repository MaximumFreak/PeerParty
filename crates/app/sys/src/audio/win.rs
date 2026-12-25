//! Windows WASAPI per-PID audio mute implementation loaded strictly from System32.

use std::sync::OnceLock;

use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};

macro_rules! vcall {
    ($obj:expr, $slot:expr, fn($($t:ty),*) -> $r:ty $(, $arg:expr)* $(,)?) => {{
        let obj = $obj as usize;
        // SAFETY: `obj` is a live COM interface pointer returned by WASAPI with a valid vtable.
        let vt = unsafe { *(obj as *const *const usize) };
        // SAFETY: `$slot` is within the interface's vtable and matches the declared signature.
        let f: unsafe extern "system" fn(usize $(, $t)*) -> $r = unsafe { std::mem::transmute(*vt.add($slot)) };
        // SAFETY: Caller passes valid arguments matching the live COM method contract.
        unsafe { f(obj $(, $arg)*) }
    }};
}

use peerparty_rt::os::windows::{Guid, com_release as release};

const CLSID_MM_DEVICE_ENUMERATOR: Guid = Guid(
    0xBCDE0395,
    0xE52F,
    0x467C,
    [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E],
);
const IID_IMM_DEVICE_ENUMERATOR: Guid = Guid(
    0xA95664D2,
    0x9614,
    0x4F35,
    [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6],
);
const IID_IAUDIO_SESSION_MANAGER2: Guid = Guid(
    0x77AA99A0,
    0x1BD6,
    0x484F,
    [0x8B, 0xC7, 0x2C, 0x65, 0x4C, 0x9A, 0x9B, 0x6F],
);
const IID_IAUDIO_SESSION_CONTROL2: Guid = Guid(
    0xBFB7FF88,
    0x7239,
    0x4FC9,
    [0x8F, 0xA2, 0x07, 0xC9, 0x50, 0xBE, 0x9C, 0x6D],
);
const IID_ISIMPLE_AUDIO_VOLUME: Guid = Guid(
    0x87CE5498,
    0x68D6,
    0x44E5,
    [0x92, 0x15, 0x6D, 0xA4, 0x7E, 0xF8, 0x83, 0xD8],
);

struct Ole32 {
    co_init: unsafe extern "system" fn(usize, u32) -> i32,
    co_uninit: unsafe extern "system" fn(),
    co_create: unsafe extern "system" fn(*const Guid, usize, u32, *const Guid, *mut usize) -> i32,
}

fn ole32() -> Option<&'static Ole32> {
    static OLE: OnceLock<Option<Ole32>> = OnceLock::new();
    OLE.get_or_init(|| {
        let name: Vec<u16> = "ole32.dll".encode_utf16().chain(Some(0)).collect();
        // SAFETY: `name` is a live NUL-terminated UTF-16 string and
        // `LOAD_LIBRARY_SEARCH_SYSTEM32` restricts loading to System32.
        let m = unsafe {
            LoadLibraryExW(
                name.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if m.is_null() {
            return None;
        }
        let get = |f: &std::ffi::CStr| {
            // SAFETY: `m` is a non-null loaded module handle for `ole32.dll` and `f` is NUL-terminated.
            unsafe { GetProcAddress(m, f.as_ptr().cast()) }
        };
        let (init, uninit, create) = (
            get(c"CoInitializeEx")?,
            get(c"CoUninitialize")?,
            get(c"CoCreateInstance")?,
        );
        // SAFETY: Each exported `ole32.dll` symbol matches the corresponding `Ole32` ABI signature.
        unsafe {
            Some(Ole32 {
                co_init: std::mem::transmute::<
                    unsafe extern "system" fn() -> isize,
                    unsafe extern "system" fn(usize, u32) -> i32,
                >(init),
                co_uninit: std::mem::transmute::<
                    unsafe extern "system" fn() -> isize,
                    unsafe extern "system" fn(),
                >(uninit),
                co_create: std::mem::transmute::<
                    unsafe extern "system" fn() -> isize,
                    unsafe extern "system" fn(
                        *const Guid,
                        usize,
                        u32,
                        *const Guid,
                        *mut usize,
                    ) -> i32,
                >(create),
            })
        }
    })
    .as_ref()
}

fn query(obj: usize, iid: &Guid) -> usize {
    let mut out = 0usize;
    if obj == 0 || vcall!(obj, 0, fn(*const Guid, *mut usize) -> i32, iid, &mut out) < 0 {
        0
    } else {
        out
    }
}

static MUTE_GATE: super::AsyncMuteGate = super::AsyncMuteGate::new();

/// Sets mute on every active WASAPI render session belonging to `pid`.
pub(super) fn apply_pid_mute(pid: u32, mute: bool) {
    apply_pids_mute_sync(&[pid], mute);
}

/// Synchronously sets mute on every active WASAPI render session belonging to any PID
/// in `pids`, preempting any in-flight background `refresh()` pass.
pub(super) fn apply_pids_mute_sync(pids: &[u32], mute: bool) {
    if pids.is_empty() {
        return;
    }
    MUTE_GATE.run_sync(|| apply_pids_mute(pids, mute, None));
}

/// Runs a batched WASAPI mute pass off the main host thread so periodic refreshes
/// never stall the 60 Hz / 1000 Hz compositor input loop, while coalescing concurrent
/// refreshes and aborting if a synchronous mute/unmute supersedes it.
pub(super) fn apply_pids_mute_async(pids: Vec<u32>, mute: bool) {
    if pids.is_empty() {
        return;
    }
    let Some(expected_gen) = MUTE_GATE.try_begin_async() else {
        return;
    };
    let spawned = std::thread::Builder::new()
        .name("peerparty-audio-mute".into())
        .spawn(move || {
            struct Reset;
            impl Drop for Reset {
                fn drop(&mut self) {
                    MUTE_GATE.end_async();
                }
            }
            let _reset = Reset;
            MUTE_GATE.run_async_if_current(expected_gen, || {
                apply_pids_mute(&pids, mute, Some(expected_gen));
            });
        });
    if spawned.is_err() {
        MUTE_GATE.end_async();
    }
}

fn apply_device_mute(device: usize, pids: &[u32], mute: bool, expected_gen: Option<u64>) {
    let mut mgr = 0usize;
    // IMMDevice::Activate (slot 3).
    if vcall!(
        device,
        3,
        fn(*const Guid, u32, usize, *mut usize) -> i32,
        &IID_IAUDIO_SESSION_MANAGER2,
        0x17,
        0,
        &mut mgr
    ) >= 0
        && mgr != 0
    {
        let mut list = 0usize;
        // IAudioSessionManager2::GetSessionEnumerator (slot 5).
        if vcall!(mgr, 5, fn(*mut usize) -> i32, &mut list) >= 0 && list != 0 {
            let mut count = 0i32;
            // IAudioSessionEnumerator::GetCount (slot 3).
            if vcall!(list, 3, fn(*mut i32) -> i32, &mut count) >= 0 {
                for i in 0..count.max(0) {
                    if expected_gen.is_some_and(|g| !MUTE_GATE.is_current(g)) {
                        break;
                    }
                    let mut ctl = 0usize;
                    // IAudioSessionEnumerator::GetSession (slot 4).
                    if vcall!(list, 4, fn(i32, *mut usize) -> i32, i, &mut ctl) < 0 || ctl == 0 {
                        continue;
                    }
                    let ctl2 = query(ctl, &IID_IAUDIO_SESSION_CONTROL2);
                    if ctl2 != 0 {
                        let mut spid = 0u32;
                        // IAudioSessionControl2::GetProcessId (slot 14).
                        if vcall!(ctl2, 14, fn(*mut u32) -> i32, &mut spid) >= 0
                            && pids.contains(&spid)
                        {
                            let vol = query(ctl, &IID_ISIMPLE_AUDIO_VOLUME);
                            if vol != 0 {
                                if expected_gen.is_none_or(|g| MUTE_GATE.is_current(g)) {
                                    // ISimpleAudioVolume::SetMute (slot 5).
                                    vcall!(
                                        vol,
                                        5,
                                        fn(i32, *const Guid) -> i32,
                                        i32::from(mute),
                                        std::ptr::null()
                                    );
                                }
                                // SAFETY: `vol` is a non-null owned `ISimpleAudioVolume` returned by `QueryInterface` above.
                                unsafe { release(vol) };
                            }
                        }
                        // SAFETY: `ctl2` is a non-null owned `IAudioSessionControl2` returned by `QueryInterface` above.
                        unsafe { release(ctl2) };
                    }
                    // SAFETY: `ctl` is a non-null owned `IAudioSessionControl` returned by `GetSession` above.
                    unsafe { release(ctl) };
                }
            }
            // SAFETY: `list` is a non-null owned `IAudioSessionEnumerator` returned by `GetSessionEnumerator` above.
            unsafe { release(list) };
        }
        // SAFETY: `mgr` is a non-null owned `IAudioSessionManager2` returned by `Activate` above.
        unsafe { release(mgr) };
    }
}

/// Sets mute on every active WASAPI render session belonging to any PID in `pids`
/// across all active render endpoints in a single COM / `IMMDeviceEnumerator` pass.
fn apply_pids_mute(pids: &[u32], mute: bool, expected_gen: Option<u64>) {
    if pids.is_empty() {
        return;
    }
    let Some(ole) = ole32() else { return };
    // COINIT_MULTITHREADED = 0. RPC_E_CHANGED_MODE means COM is already initialized
    // in STA on this thread, which is fine; only uninitialize if we succeeded here.
    // SAFETY: `ole.co_init` is resolved from System32 `ole32.dll` with a null reserved pointer.
    let init_hr = unsafe { (ole.co_init)(0, 0) };
    let did_init = init_hr == 0 || init_hr == 1;
    // CLSCTX_ALL = 0x17
    let mut enumerator = 0usize;
    // SAFETY: CLSID/IID constants match `IMMDeviceEnumerator` and `enumerator` is a valid out-pointer.
    let create_hr = unsafe {
        (ole.co_create)(
            &CLSID_MM_DEVICE_ENUMERATOR,
            0,
            0x17,
            &IID_IMM_DEVICE_ENUMERATOR,
            &mut enumerator,
        )
    };
    if create_hr >= 0 && enumerator != 0 {
        let mut collection = 0usize;
        // IMMDeviceEnumerator::EnumAudioEndpoints (slot 3): eRender=0, DEVICE_STATE_ACTIVE=1.
        if vcall!(
            enumerator,
            3,
            fn(u32, u32, *mut usize) -> i32,
            0,
            1,
            &mut collection
        ) >= 0
            && collection != 0
        {
            let mut dev_count = 0u32;
            // IMMDeviceCollection::GetCount (slot 3).
            if vcall!(collection, 3, fn(*mut u32) -> i32, &mut dev_count) >= 0 {
                for di in 0..dev_count {
                    if expected_gen.is_some_and(|g| !MUTE_GATE.is_current(g)) {
                        break;
                    }
                    let mut device = 0usize;
                    // IMMDeviceCollection::Item (slot 4).
                    if vcall!(collection, 4, fn(u32, *mut usize) -> i32, di, &mut device) >= 0
                        && device != 0
                    {
                        apply_device_mute(device, pids, mute, expected_gen);
                        // SAFETY: `device` is a non-null owned `IMMDevice` returned by `Item` above.
                        unsafe { release(device) };
                    }
                }
            }
            // SAFETY: `collection` is a non-null owned `IMMDeviceCollection` returned by `EnumAudioEndpoints` above.
            unsafe { release(collection) };
        }
        // SAFETY: `enumerator` is a non-null owned `IMMDeviceEnumerator` returned by `CoCreateInstance` above.
        unsafe { release(enumerator) };
    }
    if did_init {
        // SAFETY: Matches the successful `co_init` call above on this thread.
        unsafe { (ole.co_uninit)() };
    }
}
