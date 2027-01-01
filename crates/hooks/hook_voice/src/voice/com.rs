//! The little of COM that the sound devices need (aec.rs, endpoints.rs): sys/com.rs's
//! GUIDs and vtable calls, and Windows' audio endpoint enumerator (MMDevice API).

use std::ffi::c_void;

pub type Hresult = i32;

pub(crate) use crate::sys::com::vcall;
pub use crate::sys::com::{Guid, IID_UNKNOWN, release};
pub use crate::sys::win::wide;

const CLSID_MM_ENUMERATOR: Guid = Guid(
    0xBCDE0395,
    0xE52F,
    0x467C,
    [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E],
);
const IID_MM_ENUMERATOR: Guid = Guid(
    0xA95664D2,
    0x9614,
    0x4F35,
    [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6],
);

/// EDataFlow.
pub const RENDER: u32 = 0;
pub const CAPTURE: u32 = 1;
/// ERole.
pub const CONSOLE: u32 = 0;
pub const COMMUNICATIONS: u32 = 2;

#[link(name = "ole32")]
unsafe extern "system" {
    fn CoInitializeEx(reserved: *const c_void, flags: u32) -> Hresult;
    pub fn CoCreateInstance(
        clsid: *const Guid,
        outer: *const c_void,
        ctx: u32,
        iid: *const Guid,
        out: *mut usize,
    ) -> Hresult;
    pub fn CoTaskMemFree(p: *const c_void);
    fn PropVariantClear(v: *mut PropVariant) -> Hresult;
}

#[repr(C)]
pub struct PropVariant {
    pub vt: u16,
    pub reserved: [u16; 3],
    pub value: [u64; 2],
}

thread_local! {
    static COM_INITIALIZED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The calling thread in the multithreaded apartment (if it has none yet), and the
/// endpoint enumerator. Release it when done.
pub fn enumerator() -> Option<usize> {
    COM_INITIALIZED.with(|init| {
        if !init.get() {
            // SAFETY: Calling CoInitializeEx with COINIT_MULTITHREADED (0) and null reserved pointer
            // initializes COM on the calling thread once; S_FALSE is safe if already initialized.
            unsafe { CoInitializeEx(std::ptr::null(), 0) }; // COINIT_MULTITHREADED; S_FALSE if already
            init.set(true);
        }
    });
    let mut e = 0usize;
    // SAFETY: CLSID/IID constants are valid static GUIDs, outer is null, and `e` is a valid out-pointer.
    let hr = unsafe {
        CoCreateInstance(
            &CLSID_MM_ENUMERATOR,
            std::ptr::null(),
            1,
            &IID_MM_ENUMERATOR,
            &mut e,
        )
    };
    (hr >= 0 && e != 0).then_some(e)
}

const MAX_WIDE_LEN: usize = 32_768;

/// Reads a NUL-terminated UTF-16 string up to `MAX_WIDE_LEN` code units.
///
/// # Safety
/// `p` must be non-null and valid for reads up to the first NUL or `MAX_WIDE_LEN` `u16`s.
unsafe fn read_wide(p: *const u16) -> String {
    let mut n = 0;
    // SAFETY: Caller guarantees `p` is readable up to the first NUL or `MAX_WIDE_LEN`.
    while n < MAX_WIDE_LEN && unsafe { *p.add(n) } != 0 {
        n += 1;
    }
    // SAFETY: `p` is valid for reads of `n` UTF-16 code units up to the NUL terminator or `MAX_WIDE_LEN`.
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, n) })
}

/// A string COM allocated, freed.
pub fn take_wide(p: *mut u16) -> Option<String> {
    if p.is_null() {
        return None;
    }
    // SAFETY: `p` is a non-null NUL-terminated UTF-16 string allocated by COM.
    let s = unsafe { read_wide(p) };
    // SAFETY: `p` was allocated by COM task memory and is freed exactly once here.
    unsafe { CoTaskMemFree(p as *const c_void) };
    Some(s)
}

/// IMMDevice::GetId.
pub fn device_id(dev: usize) -> Option<String> {
    let mut p: *mut u16 = std::ptr::null_mut();
    if vcall!(dev, 5, fn(*mut *mut u16) -> Hresult, &mut p) < 0 {
        return None;
    }
    take_wide(p)
}

/// The device's name as Sound settings shows it (PKEY_Device_FriendlyName).
pub fn device_name(dev: usize) -> Option<String> {
    #[repr(C)]
    struct Key(Guid, u32);
    const FRIENDLY_NAME: Key = Key(
        Guid(
            0xA45C254E,
            0xDF1C,
            0x4EFD,
            [0x80, 0x20, 0x67, 0xD1, 0x46, 0xA8, 0x50, 0xE0],
        ),
        14,
    );
    let mut store = 0usize;
    if vcall!(dev, 4, fn(u32, *mut usize) -> Hresult, 0, &mut store) < 0 || store == 0 {
        return None;
    }
    let mut v = PropVariant {
        vt: 0,
        reserved: [0; 3],
        value: [0; 2],
    };
    let ok = vcall!(
        store,
        5,
        fn(*const Key, *mut PropVariant) -> Hresult,
        &FRIENDLY_NAME,
        &mut v
    ) >= 0;
    // SAFETY: `store` is a live `IPropertyStore` returned by `OpenPropertyStore`.
    unsafe { release(store) };
    // VT_LPWSTR
    let name = if ok && v.vt == 31 {
        let p = v.value[0] as usize as *const u16;
        // SAFETY: `v.vt == VT_LPWSTR` and `p` is a non-null NUL-terminated UTF-16 string owned by `v`.
        (!p.is_null()).then(|| unsafe { read_wide(p) })
    } else {
        None
    };
    // SAFETY: `v` was initialized as a valid `PropVariant` and populated by `IPropertyStore::GetValue`.
    unsafe { PropVariantClear(&mut v) };
    name
}

/// The default endpoint of `flow` for `role`.
pub fn default_device(enumerator: usize, flow: u32, role: u32) -> Option<usize> {
    let mut def = 0usize;
    // Every endpoint, as Windows has them (a split-screen copy's game sees fewer).
    crate::input::audio_unfiltered(|| {
        vcall!(
            enumerator,
            4,
            fn(u32, u32, *mut usize) -> Hresult,
            flow,
            role,
            &mut def
        ) >= 0
            && def != 0
    })
    .then_some(def)
}

/// The active endpoints of `flow`, in the enumerator's order (the order the Voice Capture
/// DSP numbers them in). Release each.
pub fn active_devices(enumerator: usize, flow: u32) -> Vec<usize> {
    let mut coll = 0usize;
    // DEVICE_STATE_ACTIVE
    if crate::input::audio_unfiltered(|| {
        vcall!(
            enumerator,
            3,
            fn(u32, u32, *mut usize) -> Hresult,
            flow,
            1,
            &mut coll
        )
    }) < 0
        || coll == 0
    {
        return Vec::new();
    }
    let mut count = 0u32;
    vcall!(coll, 3, fn(*mut u32) -> Hresult, &mut count);
    let mut out = Vec::new();
    for i in 0..count {
        let mut dev = 0usize;
        if vcall!(coll, 4, fn(u32, *mut usize) -> Hresult, i, &mut dev) >= 0 && dev != 0 {
            out.push(dev);
        }
    }
    // SAFETY: `coll` is a live `IMMDeviceCollection` returned by `EnumAudioEndpoints`.
    unsafe { release(coll) };
    out
}

/// IMMDeviceEnumerator::GetDevice. Release it.
pub fn device_by_id(enumerator: usize, id: &str) -> Option<usize> {
    let w = wide(id);
    let mut dev = 0usize;
    (crate::input::audio_unfiltered(|| {
        vcall!(
            enumerator,
            5,
            fn(*const u16, *mut usize) -> Hresult,
            w.as_ptr(),
            &mut dev
        )
    }) >= 0
        && dev != 0)
        .then_some(dev)
}
