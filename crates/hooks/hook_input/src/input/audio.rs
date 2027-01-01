//! A split-screen copy's game doesn't see the sound devices of controllers that aren't
//! its own. A DualSense on USB is a sound device too (its speaker and haptics), and a
//! game that plays to it from every copy sounds on one player's controller for all of
//! them. Windows' endpoint enumerator (IMMDeviceEnumerator, mmdevapi.dll) is hooked
//! before the game's first one is made in a copy in a pane (games pick their sound
//! devices at start, before the copy has a controller): mmdevapi's `DllGetClassObject`
//! by export when it loads, then its class factory's `CreateInstance`, whose enumerator
//! gives the methods. `EnumAudioEndpoints`' collection leaves out the endpoints in the
//! same device container as a HID game controller that isn't this copy's (`GetCount`,
//! `Item`), `GetDevice` doesn't find them, and `GetDefaultAudioEndpoint` gives the first
//! endpoint left when the default is one of them. An XInput controller's headset
//! (XInput's own audio calls) is left alone, as its reads are. A controller built into
//! the PC (a handheld's) shares its container with the PC's own speakers and microphone,
//! which are never left out.
//!
//! Before the copy has a controller every controller's sound device is left out, so the
//! one that becomes its own only has its sound if the game looks for devices again.
//! PeerParty's own voice chat sees every endpoint (`unfiltered`): the echo canceller
//! numbers them as Windows does.

use peerparty_base::sync::traced::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::{arm_detour as arm, device, lock_state, module, proc_addr, slot};
use crate::log;
use crate::sys::com::{Guid, release, vcall};
use crate::sys::detour::DetourSlot;

type EnumEndpoints = unsafe extern "system" fn(usize, u32, u32, *mut usize) -> i32;
type GetDefault = unsafe extern "system" fn(usize, u32, u32, *mut usize) -> i32;
type GetDevice = unsafe extern "system" fn(usize, *const u16, *mut usize) -> i32;
type GetCount = unsafe extern "system" fn(usize, *mut u32) -> i32;
type Item = unsafe extern "system" fn(usize, u32, *mut usize) -> i32;
type GetClassObject = unsafe extern "system" fn(*const Guid, *const Guid, *mut usize) -> i32;
type CreateInstance = unsafe extern "system" fn(usize, usize, *const Guid, *mut usize) -> i32;

struct AudioDetours {
    enum_endpoints: DetourSlot<EnumEndpoints>,
    default: DetourSlot<GetDefault>,
    get_device: DetourSlot<GetDevice>,
    count: DetourSlot<GetCount>,
    item: DetourSlot<Item>,
    class_object: DetourSlot<GetClassObject>,
    create: DetourSlot<CreateInstance>,
    busy: AtomicBool,
}

impl AudioDetours {
    const fn new() -> Self {
        Self {
            enum_endpoints: DetourSlot::new(),
            default: DetourSlot::new(),
            get_device: DetourSlot::new(),
            count: DetourSlot::new(),
            item: DetourSlot::new(),
            class_object: DetourSlot::new(),
            create: DetourSlot::new(),
            busy: AtomicBool::new(false),
        }
    }
}

static DETOURS: AudioDetours = AudioDetours::new();

thread_local! {
    /// PeerParty's own calls on this thread (voice chat): every endpoint.
    static UNFILTERED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `f` with this copy's sound devices as Windows has them, none left out:
/// PeerParty's own voice chat, whose echo canceller numbers endpoints as Windows does.
pub fn unfiltered<R>(f: impl FnOnce() -> R) -> R {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            UNFILTERED.with(|u| u.set(self.0));
        }
    }
    let _guard = Reset(UNFILTERED.with(|u| u.replace(true)));
    f()
}

fn bypassed() -> bool {
    UNFILTERED.with(std::cell::Cell::get)
}

/// The device containers looked up last, for a moment for the same seat (looking means
/// opening every HID device).
type Cached = Option<(std::time::Instant, (bool, u64), Arc<[[u8; 16]]>)>;

/// Consolidated runtime state for split-screen audio endpoint filtering.
///
/// # Lock ordering
/// `filtered` (`input.audio.filtered`) and `cache` (`input.audio.cache`) are independent
/// leaf mutexes; never hold both at the same time, and never hold either across COM or
/// Win32 calls.
struct AudioState {
    /// Collections handed to the game with endpoints left out: the indices kept.
    filtered: Mutex<Vec<(usize, Vec<u32>)>>,
    /// Cached HID container IDs of other players' controllers.
    cache: Mutex<Cached>,
}

impl AudioState {
    const fn new() -> Self {
        Self {
            filtered: Mutex::new("input.audio.filtered", Vec::new()),
            cache: Mutex::new("input.audio.cache", None),
        }
    }
}

static STATE: AudioState = AudioState::new();

const E_NOTFOUND: i32 = 0x8007_0490_u32 as i32;
const E_INVALIDARG: i32 = 0x8007_0057_u32 as i32;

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

#[link(name = "ole32")]
unsafe extern "system" {
    fn CoInitializeEx(reserved: *const std::ffi::c_void, flags: u32) -> i32;
    fn CoUninitialize();
    fn CoCreateInstance(
        clsid: *const Guid,
        outer: *const std::ffi::c_void,
        ctx: u32,
        iid: *const Guid,
        out: *mut usize,
    ) -> i32;
    fn CoTaskMemFree(pv: *const std::ffi::c_void);
    fn PropVariantClear(v: *mut PropVariant) -> i32;
}

#[repr(C)]
struct PropVariant {
    vt: u16,
    reserved: [u16; 3],
    value: [u64; 2],
}

/// `PROPERTYKEY` / `DEVPROPKEY`: a format id and a property id.
#[repr(C)]
struct Key(Guid, u32);

/// PKEY_Device_ContainerId (DEVPKEY_Device_ContainerId): which physical device it's in.
const CONTAINER_ID: Key = Key(
    Guid(
        0x8C7ED206,
        0x3F8A,
        0x4827,
        [0xB3, 0xAB, 0xAE, 0x9E, 0x1F, 0xAE, 0xFC, 0x6C],
    ),
    2,
);
/// DEVPKEY_Device_InstanceId.
const INSTANCE_ID: Key = Key(
    Guid(
        0x78C34FC8,
        0x104A,
        0x4ACA,
        [0x9E, 0xA4, 0x52, 0x4D, 0x52, 0x99, 0x6E, 0x57],
    ),
    256,
);
/// PKEY_Device_FriendlyName, for the log.
const FRIENDLY_NAME: Key = Key(
    Guid(
        0xA45C254E,
        0xDF1C,
        0x4EFD,
        [0x80, 0x20, 0x67, 0xD1, 0x46, 0xA8, 0x50, 0xE0],
    ),
    14,
);

/// Hooks the endpoint enumerator: mmdevapi.dll's `DllGetClassObject` at once (by export:
/// nothing in it is called, and mmdevapi.dll may just be loading), so the game's first
/// enumerator already has them; and an enumerator of the hook's own, off the calling
/// thread, for one the game made before. Once.
pub fn install() {
    if let Some(m) = module("mmdevapi.dll")
        && let Some(a) = proc_addr(m, c"DllGetClassObject".as_ptr().cast())
        && arm(
            &DETOURS.class_object,
            a,
            class_object as GetClassObject,
            "mmdevapi DllGetClassObject",
        ) > 0
    {
        log!(
            "input: sound devices: mmdevapi's class object hooked (the game's first enumerator leaves out other players' controllers' sound devices)"
        );
    }
    if DETOURS.enum_endpoints.get().is_some() || DETOURS.busy.swap(true, Ordering::Relaxed) {
        return;
    }
    let spawned = std::thread::Builder::new().name("peerparty-audio".into()).spawn(|| {
        // SAFETY: Runs on a dedicated worker thread outside the loader lock.
        let n = unsafe { install_on_own_thread() };
        if n > 0 {
            log!("input: sound devices: {n} enumerator calls hooked (other players' controllers' sound devices are left out)");
        }
        DETOURS.busy.store(false, Ordering::Relaxed);
    });
    if spawned.is_err() {
        DETOURS.busy.store(false, Ordering::Relaxed);
    }
}

/// Initializes COM on a worker thread, creates an `IMMDeviceEnumerator`, and hooks its vtable.
///
/// # Safety
/// Must be called off the Windows loader lock on a thread where `CoInitializeEx`/`CoUninitialize` is safe.
unsafe fn install_on_own_thread() -> usize {
    // S_OK or S_FALSE: this call's to undo.
    // SAFETY: Standard ole32 COM initialization with null reserved pointer off the loader lock.
    let inited = unsafe { CoInitializeEx(std::ptr::null(), 0) } >= 0;
    let mut e = 0usize;
    // SAFETY: Valid CLSID/IID constants and writable stack out-pointer `e`.
    let n = if unsafe {
        CoCreateInstance(
            &CLSID_MM_ENUMERATOR,
            std::ptr::null(),
            1,
            &IID_MM_ENUMERATOR,
            &mut e,
        )
    } >= 0
        && e != 0
    {
        let n = hook_enumerator(e);
        // SAFETY: `e` is a live `IMMDeviceEnumerator` returned by `CoCreateInstance`.
        unsafe { release(e) };
        n
    } else {
        0
    };
    if inited {
        // SAFETY: Balances the successful `CoInitializeEx` call on this thread.
        unsafe { CoUninitialize() };
    }
    n
}

/// Hooks the methods of enumerator `e` (EnumAudioEndpoints 3, GetDefaultAudioEndpoint 4,
/// GetDevice 5) and of its collections (GetCount 3, Item 4).
fn hook_enumerator(e: usize) -> usize {
    let mut n = 0;
    n += arm(
        &DETOURS.enum_endpoints,
        slot(e, 3),
        enum_endpoints as EnumEndpoints,
        "EnumAudioEndpoints",
    );
    n += arm(
        &DETOURS.default,
        slot(e, 4),
        default_endpoint as GetDefault,
        "GetDefaultAudioEndpoint",
    );
    n += arm(
        &DETOURS.get_device,
        slot(e, 5),
        get_device as GetDevice,
        "GetDevice",
    );
    if DETOURS.count.get().is_none() {
        // A collection, for its class's methods: every endpoint, any state (through the
        // real call: the hooked one may leave some out).
        let mut coll = 0usize;
        match DETOURS.enum_endpoints.get() {
            // SAFETY: `e` is a live `IMMDeviceEnumerator` and `coll` is a writable out-pointer.
            Some(h) => unsafe { h.call(e, 2, 0xF, &mut coll) },
            None => vcall!(e, 3, fn(u32, u32, *mut usize) -> i32, 2, 0xF, &mut coll),
        };
        if coll != 0 {
            n += arm(
                &DETOURS.count,
                slot(coll, 3),
                get_count as GetCount,
                "IMMDeviceCollection::GetCount",
            );
            n += arm(
                &DETOURS.item,
                slot(coll, 4),
                item as Item,
                "IMMDeviceCollection::Item",
            );
            // SAFETY: `coll` is a live `IMMDeviceCollection` returned by `EnumAudioEndpoints`.
            unsafe { release(coll) };
        }
    }
    n
}

crate::sys::ffi::ffi_fn! {
    /// mmdevapi's class object, asked for by COM when the game makes an enumerator: the
    /// factory's `CreateInstance` is hooked, which hooks the enumerator it makes. COM calls
    /// this once the DLL has loaded, outside the loader lock.
    unsafe extern "system" fn class_object(clsid: *const Guid, iid: *const Guid, out: *mut usize) -> i32 {
        // SAFETY: Forwards the caller's `DllGetClassObject` arguments to the real export.
        let hr = DETOURS.class_object.call_or(E_NOTFOUND, |h| unsafe { h.call(clsid, iid, out) });
        // SAFETY: `out` and `clsid` are non-null and `DllGetClassObject` succeeded.
        if hr >= 0 && !clsid.is_null() && !out.is_null() && unsafe { *out } != 0 && unsafe { &*clsid } == &CLSID_MM_ENUMERATOR && !DETOURS.create.is_armed() {
            // SAFETY: `out` is non-null and holds a live `IClassFactory` pointer.
            let factory = unsafe { *out };
            // IClassFactory::CreateInstance is slot 3.
            // SAFETY: `factory` is a live COM interface pointer with `CreateInstance` at vtable slot 3.
            let at = unsafe { *(*(factory as *const *const usize)).add(3) };
            arm(&DETOURS.create, at, create_instance as CreateInstance, "mmdevapi IClassFactory::CreateInstance");
        }
        hr
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create_instance(this: usize, outer: usize, iid: *const Guid, out: *mut usize) -> i32 {
        // SAFETY: Forwards the caller's `IClassFactory::CreateInstance` arguments to the real method.
        let hr = DETOURS.create.call_or(E_NOTFOUND, |h| unsafe { h.call(this, outer, iid, out) });
        // SAFETY: `out` is non-null and `CreateInstance` succeeded.
        if hr >= 0 && !out.is_null() && unsafe { *out } != 0 && !DETOURS.enum_endpoints.is_armed() && crate::window::in_pane() {
            // SAFETY: `out` is non-null and holds a live COM object pointer.
            let made = unsafe { *out };
            let mut e = 0usize;
            // The enumerator interface, whichever the game asked for.
            if vcall!(made, 0, fn(*const Guid, *mut usize) -> i32, &IID_MM_ENUMERATOR, &mut e) >= 0 && e != 0 {
                let n = hook_enumerator(e);
                // SAFETY: `e` is a live `IMMDeviceEnumerator` returned by `QueryInterface`.
                unsafe { release(e) };
                // Two threads making their first enumerators at once both get here: the
                // second finds its calls hooked already, and says nothing.
                if n > 0 {
                    log!("input: sound devices: the game's first enumerator: {n} of its calls hooked (other players' controllers' sound devices are left out)");
                }
            }
        }
        hr
    }
}

/// Controllers changed: which devices are other players' is looked at again.
pub(super) fn devices_changed() {
    *lock_state(&STATE.cache, "input.audio.cache") = None;
}

/// The container of devices built into the PC (`GUID_CONTAINER_ID_BASE`,
/// {00000000-0000-0000-FFFF-FFFFFFFFFFFF}): a handheld's own controller is in it, and so
/// are its speakers and microphone.
const BUILT_IN: [u8; 16] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
];

/// Whether endpoints in container `c` may be left out: not one no device names
/// (GUID_NULL), nor the PC's own.
fn separable(c: &[u8; 16]) -> bool {
    *c != [0; 16] && *c != BUILT_IN
}

fn empty_containers() -> Arc<[[u8; 16]]> {
    static EMPTY: std::sync::OnceLock<Arc<[[u8; 16]]>> = std::sync::OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::from([])))
}

/// The device containers of the HID game controllers that aren't this copy's (none
/// outside split screen; all of them before the copy has a controller). XInput
/// controllers' HID sides are left out (see the module's note).
fn others_containers() -> Arc<[[u8; 16]]> {
    let seat = match super::topology() {
        super::Policy::Virtual(snap) => Some(snap),
        // Not told its seat yet: a copy in a pane has none.
        _ if !super::shm::attached() && crate::window::in_pane() => None,
        _ => return empty_containers(),
    };
    let who = (seat.is_some(), super::seat_stamp());
    if let Some((at, w, c)) = lock_state(&STATE.cache, "input.audio.cache").as_ref()
        && *w == who
        && at.elapsed() < std::time::Duration::from_secs(2)
    {
        return Arc::clone(c);
    }
    let found: Arc<[[u8; 16]]> = device::hid_interface_paths()
        .into_iter()
        .filter(|p| !device::is_xinput_path(p))
        .filter_map(|p| {
            let d = device::of_path(&p)?;
            let own = seat.as_ref().is_some_and(|s| device::is_own(&d, s));
            (d.controller && !own).then(|| container_of_interface(&p)).flatten()
        })
        .filter(|c| {
            let keep = separable(c);
            if !keep {
                crate::log_throttled!(1, |_| {
                    log!("input: sound devices: a controller is built into the PC (or names no container): the PC's own sound devices are never left out");
                });
            }
            keep
        })
        .collect::<Vec<_>>()
        .into();
    *lock_state(&STATE.cache, "input.audio.cache") =
        Some((std::time::Instant::now(), who, Arc::clone(&found)));
    found
}

/// The device container of the device interface `path` (NUL-terminated), from
/// cfgmgr32.dll.
fn container_of_interface(path: &[u16]) -> Option<[u8; 16]> {
    type IfaceProp =
        unsafe extern "system" fn(*const u16, *const Key, *mut u32, *mut u8, *mut u32, u32) -> u32;
    type Locate = unsafe extern "system" fn(*mut u32, *const u16, u32) -> u32;
    type NodeProp =
        unsafe extern "system" fn(u32, *const Key, *mut u32, *mut u8, *mut u32, u32) -> u32;
    let m = module("cfgmgr32.dll")?;
    // SAFETY: Export address from `cfgmgr32.dll` matches `CM_Get_Device_Interface_PropertyW`.
    let iface: IfaceProp = unsafe {
        std::mem::transmute(proc_addr(
            m,
            c"CM_Get_Device_Interface_PropertyW".as_ptr().cast(),
        )?)
    };
    // SAFETY: Export address from `cfgmgr32.dll` matches `CM_Locate_DevNodeW`.
    let locate: Locate =
        unsafe { std::mem::transmute(proc_addr(m, c"CM_Locate_DevNodeW".as_ptr().cast())?) };
    // SAFETY: Export address from `cfgmgr32.dll` matches `CM_Get_DevNode_PropertyW`.
    let node: NodeProp =
        unsafe { std::mem::transmute(proc_addr(m, c"CM_Get_DevNode_PropertyW".as_ptr().cast())?) };
    let mut id = [0u16; 512];
    let (mut ty, mut size) = (0u32, (id.len() * 2) as u32);
    // SAFETY: `path` is NUL-terminated and `id` is writable for `size` bytes.
    if unsafe {
        iface(
            path.as_ptr(),
            &INSTANCE_ID,
            &mut ty,
            id.as_mut_ptr().cast(),
            &mut size,
            0,
        )
    } != 0
    {
        return None;
    }
    let mut inst = 0u32;
    // SAFETY: `id` holds a NUL-terminated instance ID written by `CM_Get_Device_Interface_PropertyW`.
    if unsafe { locate(&mut inst, id.as_ptr(), 0) } != 0 {
        return None;
    }
    let mut guid = [0u8; 16];
    let mut size = 16u32;
    // SAFETY: `guid` is writable for 16 bytes and `inst` is a valid devnode handle.
    (unsafe {
        node(
            inst,
            &CONTAINER_ID,
            &mut ty,
            guid.as_mut_ptr(),
            &mut size,
            0,
        )
    } == 0
        && size == 16)
        .then_some(guid)
}

/// A property of endpoint `dev` (IMMDevice::OpenPropertyStore, IPropertyStore::GetValue):
/// Reads a NUL-terminated UTF-16 string up to 512 code units.
///
/// # Safety
/// `s` must be non-null and readable up to the first NUL or 512 `u16` elements.
unsafe fn read_wide_512(s: *const u16) -> String {
    let mut n = 0;
    // SAFETY: Caller guarantees `s` is readable up to the first NUL or 512 code units.
    while n < 512 && unsafe { *s.add(n) } != 0 {
        n += 1;
    }
    // SAFETY: `s` is readable for `n` `u16` elements verified above.
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(s, n) })
}

/// a GUID (VT_CLSID) or a string (VT_LPWSTR).
fn endpoint_prop(dev: usize, key: &Key) -> (Option<[u8; 16]>, Option<String>) {
    let mut store = 0usize;
    if vcall!(dev, 4, fn(u32, *mut usize) -> i32, 0, &mut store) < 0 || store == 0 {
        return (None, None);
    }
    let mut v = PropVariant {
        vt: 0,
        reserved: [0; 3],
        value: [0; 2],
    };
    let ok = vcall!(
        store,
        5,
        fn(*const Key, *mut PropVariant) -> i32,
        key,
        &mut v
    ) >= 0;
    // SAFETY: `store` is a live `IPropertyStore` returned by `OpenPropertyStore`.
    unsafe { release(store) };
    let p = v.value[0] as usize;
    let out = match (ok, v.vt) {
        // SAFETY: `v.vt == 72` (`VT_CLSID`) guarantees `p` points to a valid 16-byte GUID until `PropVariantClear`.
        (true, 72) if p != 0 => (Some(unsafe { *(p as *const [u8; 16]) }), None),
        // SAFETY: `v.vt == 31` (`VT_LPWSTR`) guarantees `p` points to a NUL-terminated UTF-16 string.
        (true, 31) if p != 0 => (None, Some(unsafe { read_wide_512(p as *const u16) })),
        _ => (None, None),
    };
    // SAFETY: `v` was initialized and populated by `IPropertyStore::GetValue`.
    unsafe { PropVariantClear(&mut v) };
    out
}

const WINEPULSE_DEFAULT_RENDER: &str = "PulseAudio Output";

fn is_winepulse_default_render(name: &str) -> bool {
    name.eq_ignore_ascii_case(WINEPULSE_DEFAULT_RENDER)
}

/// Windows/Wine MMDevice render endpoint IDs start with `{0.0.0.` (`eRender`), whereas
/// capture endpoint IDs start with `{0.0.1.` (`eCapture`).
fn is_render_endpoint_id(id: &str) -> bool {
    id.starts_with("{0.0.0.")
}

/// Pure helper: whether `winepulse.drv` render endpoints should be steered to the default
/// `"PulseAudio Output"` endpoint (empty `pulse_name`) so `PULSE_SINK`/`PIPEWIRE_NODE`
/// and runtime PipeWire/PulseAudio sink moves aren't blocked by `PA_STREAM_DONT_MOVE`.
fn wine_audio_routing_active(
    is_wine: bool,
    in_pane: bool,
    pulse_sink: Option<&str>,
    pipewire_node: Option<&str>,
    pulse_prop: Option<&str>,
) -> bool {
    is_wine
        && (in_pane
            || pulse_sink.is_some_and(|v| !v.trim().is_empty())
            || pipewire_node.is_some_and(|v| !v.trim().is_empty())
            || pulse_prop.is_some_and(|v| v.contains("peerparty.slot=")))
}

fn steer_wine_render_active() -> bool {
    if !crate::sys::wine::is_wine() {
        return false;
    }
    let pulse_sink = std::env::var("PULSE_SINK").ok();
    let pipewire_node = std::env::var("PIPEWIRE_NODE").ok();
    let pulse_prop = std::env::var("PULSE_PROP").ok();
    wine_audio_routing_active(
        true,
        crate::window::in_pane(),
        pulse_sink.as_deref(),
        pipewire_node.as_deref(),
        pulse_prop.as_deref(),
    )
}

/// Reads `IMMDevice::GetId` (vtable slot 5) and frees the COM-allocated string.
fn endpoint_id(dev: usize) -> Option<String> {
    let mut p: *mut u16 = std::ptr::null_mut();
    if vcall!(dev, 5, fn(*mut *mut u16) -> i32, &mut p) < 0 || p.is_null() {
        return None;
    }
    // SAFETY: `IMMDevice::GetId` returns a NUL-terminated UTF-16 COM string.
    let s = unsafe { read_wide_512(p) };
    // SAFETY: `p` was allocated by COM task allocator in `IMMDevice::GetId`.
    unsafe { CoTaskMemFree(p.cast()) };
    Some(s)
}

/// Whether endpoint `dev` is in one of `containers`.
fn hidden(dev: usize, containers: &[[u8; 16]]) -> bool {
    !containers.is_empty()
        && endpoint_prop(dev, &CONTAINER_ID)
            .0
            .is_some_and(|c| containers.contains(&c))
}

fn left_out(dev: usize) {
    let name = endpoint_prop(dev, &FRIENDLY_NAME)
        .1
        .unwrap_or_else(|| "a sound device".into());
    crate::log::throttled_key(("input: audio left out", &name), 1, |_| {
        log!(
            "input: sound devices: \"{name}\" is another player's controller's (or a controller while this copy has none): left out for this copy's game"
        );
    });
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn enum_endpoints(this: usize, flow: u32, mask: u32, out: *mut usize) -> i32 {
        // SAFETY: Forwards the caller's `EnumAudioEndpoints` arguments to the real method.
        let hr = DETOURS.enum_endpoints.call_or(E_NOTFOUND, |h| unsafe { h.call(this, flow, mask, out) });
        if hr < 0 || out.is_null() {
            return hr;
        }
        // SAFETY: `out` is non-null and `EnumAudioEndpoints` succeeded.
        let coll = unsafe { *out };
        let mut filtered = lock_state(&STATE.filtered, "input.audio.filtered");
        filtered.retain(|(c, _)| *c != coll);
        drop(filtered);
        if bypassed() {
            return hr;
        }
        let (Some(count), Some(item)) = (DETOURS.count.get(), DETOURS.item.get()) else { return hr };
        let containers = others_containers();
        let steer_wine = (flow == 0 || flow == 2) && steer_wine_render_active();
        if coll == 0 || (containers.is_empty() && !steer_wine) {
            return hr;
        }
        let mut n = 0u32;
        // SAFETY: `coll` is a live `IMMDeviceCollection` and `n` is a writable out-pointer.
        unsafe { count.call(coll, &mut n) };
        let mut kept = Vec::with_capacity(n as usize);
        if steer_wine {
            let mut has_pulse_default = false;
            let mut candidates = Vec::with_capacity(n as usize);
            for i in 0..n {
                let mut dev = 0usize;
                // SAFETY: `coll` is live and `dev` is a writable out-pointer.
                if unsafe { item.call(coll, i, &mut dev) } < 0 || dev == 0 {
                    candidates.push((i, false));
                    continue;
                }
                let is_hidden = hidden(dev, &containers);
                if is_hidden {
                    left_out(dev);
                    // SAFETY: `dev` is a live `IMMDevice` returned by `Item`.
                    unsafe { release(dev) };
                    continue;
                }
                let is_render = flow == 0
                    || endpoint_id(dev)
                        .as_deref()
                        .is_some_and(is_render_endpoint_id);
                let is_default = is_render
                    && endpoint_prop(dev, &FRIENDLY_NAME)
                        .1
                        .as_deref()
                        .is_some_and(is_winepulse_default_render);
                if is_default {
                    has_pulse_default = true;
                }
                candidates.push((i, is_render && !is_default));
                // SAFETY: `dev` is a live `IMMDevice` returned by `Item`.
                unsafe { release(dev) };
            }
            for (i, non_default_render) in candidates {
                if has_pulse_default && non_default_render {
                    crate::log_throttled!(1, |_| {
                        log!("input: sound devices: hiding non-default winepulse render endpoints so per-slot PULSE_SINK/PIPEWIRE_NODE routing and runtime sink moves work");
                    });
                } else {
                    kept.push(i);
                }
            }
        } else {
            for i in 0..n {
                let mut dev = 0usize;
                // SAFETY: `coll` is live and `dev` is a writable out-pointer.
                if unsafe { item.call(coll, i, &mut dev) } < 0 || dev == 0 {
                    kept.push(i);
                    continue;
                }
                if hidden(dev, &containers) {
                    left_out(dev);
                } else {
                    kept.push(i);
                }
                // SAFETY: `dev` is a live `IMMDevice` returned by `Item`.
                unsafe { release(dev) };
            }
        }
        if kept.len() < n as usize {
            let mut filtered = lock_state(&STATE.filtered, "input.audio.filtered");
            if filtered.len() >= 32 {
                filtered.remove(0);
            }
            filtered.push((coll, kept));
        }
        hr
    }
}

crate::sys::ffi::ffi_fn! {
    /// The default endpoint, unless it's another player's controller's: then the first
    /// endpoint of its flow left for this copy (none: not found).
    unsafe extern "system" fn default_endpoint(this: usize, flow: u32, role: u32, out: *mut usize) -> i32 {
        // SAFETY: Forwards the caller's `GetDefaultAudioEndpoint` arguments to the real method.
        let hr = DETOURS.default.call_or(E_NOTFOUND, |h| unsafe { h.call(this, flow, role, out) });
        // SAFETY: `out` is non-null and `GetDefaultAudioEndpoint` succeeded.
        if hr < 0 || out.is_null() || unsafe { *out } == 0 || bypassed() {
            return hr;
        }
        // SAFETY: `out` is non-null and holds a live `IMMDevice` pointer.
        let dev = unsafe { *out };
        let containers = others_containers();
        if !hidden(dev, &containers) {
            return hr;
        }
        left_out(dev);
        // SAFETY: `dev` is a live `IMMDevice` returned by `GetDefaultAudioEndpoint`.
        unsafe { release(dev) };
        // SAFETY: `out` is non-null; clears it after releasing the hidden device.
        unsafe { *out = 0 };
        // The active endpoints of `flow` (DEVICE_STATE_ACTIVE), through the hooks: the
        // first one left.
        let mut coll = 0usize;
        // SAFETY: `this` is a live `IMMDeviceEnumerator` and `coll` is a writable out-pointer.
        if unsafe { enum_endpoints(this, flow, 1, &mut coll) } < 0 || coll == 0 {
            return E_NOTFOUND;
        }
        let mut first = 0usize;
        let mut n = 0u32;
        // SAFETY: `coll` is a live `IMMDeviceCollection` and `n` is a writable out-pointer.
        unsafe { get_count(coll, &mut n) };
        if n > 0 {
            // SAFETY: `coll` is live with `n > 0` and `first` is a writable out-pointer.
            unsafe { item(coll, 0, &mut first) };
        }
        lock_state(&STATE.filtered, "input.audio.filtered").retain(|(c, _)| *c != coll);
        // SAFETY: `coll` is a live `IMMDeviceCollection` returned by `enum_endpoints`.
        unsafe { release(coll) };
        if first == 0 {
            log!("input: sound devices: the default one is another player's controller's, and no other is there: none");
            return E_NOTFOUND;
        }
        let name = endpoint_prop(first, &FRIENDLY_NAME).1.unwrap_or_else(|| "another".into());
        crate::log::throttled_key(("input: audio default", &name), 1, |_| {
            log!("input: sound devices: the default one is another player's controller's: \"{name}\" instead");
        });
        // SAFETY: `out` is non-null; returns the replacement `IMMDevice`.
        unsafe { *out = first };
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_device(this: usize, id: *const u16, out: *mut usize) -> i32 {
        // SAFETY: Forwards the caller's `GetDevice` arguments to the real method.
        let hr = DETOURS.get_device.call_or(E_NOTFOUND, |h| unsafe { h.call(this, id, out) });
        // SAFETY: `out` is non-null and `GetDevice` succeeded.
        if hr < 0 || out.is_null() || unsafe { *out } == 0 || bypassed() {
            return hr;
        }
        // SAFETY: `out` is non-null and holds a live `IMMDevice` pointer.
        let dev = unsafe { *out };
        let containers = others_containers();
        if hidden(dev, &containers) {
            left_out(dev);
            // SAFETY: `dev` is a live `IMMDevice` returned by `GetDevice`.
            unsafe { release(dev) };
            // SAFETY: `out` is non-null; clears it after releasing the hidden device.
            unsafe { *out = 0 };
            return E_NOTFOUND;
        }
        if steer_wine_render_active()
            && endpoint_id(dev)
                .as_deref()
                .is_some_and(is_render_endpoint_id)
            && !endpoint_prop(dev, &FRIENDLY_NAME)
                .1
                .as_deref()
                .is_some_and(is_winepulse_default_render)
            && let Some(def_fn) = DETOURS.default.get()
        {
            let mut def = 0usize;
            // SAFETY: `this` is a live `IMMDeviceEnumerator` and `def` is a writable out-pointer.
            if unsafe { def_fn.call(this, 0, 0, &mut def) } >= 0 && def != 0 {
                if endpoint_prop(def, &FRIENDLY_NAME)
                    .1
                    .as_deref()
                    .is_some_and(is_winepulse_default_render)
                {
                    crate::log_throttled!(1, |_| {
                        log!("input: sound devices: steering non-default winepulse GetDevice render lookup to default PulseAudio Output");
                    });
                    // SAFETY: `dev` is a live `IMMDevice` returned by `GetDevice`.
                    unsafe { release(dev) };
                    // SAFETY: `out` is non-null; returns the steered default render endpoint.
                    unsafe { *out = def };
                    return 0;
                }
                // SAFETY: `def` is a live `IMMDevice` returned by `GetDefaultAudioEndpoint`.
                unsafe { release(def) };
            }
        }
        hr
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_count(coll: usize, n: *mut u32) -> i32 {
        // SAFETY: Forwards the caller's `GetCount` arguments to the real method.
        let hr = DETOURS.count.call_or(E_NOTFOUND, |h| unsafe { h.call(coll, n) });
        if hr >= 0
            && !n.is_null()
            && !bypassed()
            && let Some(k) = lock_state(&STATE.filtered, "input.audio.filtered").iter().find(|(c, _)| *c == coll).map(|(_, k)| k.len())
        {
            // SAFETY: Checked `n` is non-null; writes the filtered endpoint count.
            unsafe { *n = k as u32 };
        }
        hr
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn item(coll: usize, i: u32, out: *mut usize) -> i32 {
        let Some(real) = DETOURS.item.get() else { return E_NOTFOUND };
        if bypassed() {
            // SAFETY: Forwards `Item` unfiltered when bypassed.
            return unsafe { real.call(coll, i, out) };
        }
        let mapped = lock_state(&STATE.filtered, "input.audio.filtered").iter().find(|(c, _)| *c == coll).map(|(_, k)| k.get(i as usize).copied());
        match mapped {
            // SAFETY: Collection is not filtered; forwards the original index.
            None => unsafe { real.call(coll, i, out) },
            // SAFETY: `j` is a valid underlying index stored during `enum_endpoints`.
            Some(Some(j)) => unsafe { real.call(coll, j, out) },
            Some(None) => {
                if !out.is_null() {
                    // SAFETY: Checked `out` is non-null; clears it on out-of-range index.
                    unsafe { *out = 0 };
                }
                E_INVALIDARG
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        bypassed, is_render_endpoint_id, is_winepulse_default_render, unfiltered,
        wine_audio_routing_active,
    };

    #[test]
    fn wine_audio_routing_helpers_match_render_endpoints_and_routing_env() {
        assert!(is_winepulse_default_render("PulseAudio Output"));
        assert!(is_winepulse_default_render("pulseaudio output"));
        assert!(!is_winepulse_default_render("HDMI / DisplayPort"));

        assert!(is_render_endpoint_id("{0.0.0.00000000}.{abc}"));
        assert!(!is_render_endpoint_id("{0.0.1.00000000}.{abc}"));

        assert!(!wine_audio_routing_active(
            false,
            true,
            Some("sink"),
            None,
            None
        ));
        assert!(!wine_audio_routing_active(true, false, None, None, None));
        assert!(wine_audio_routing_active(true, true, None, None, None));
        assert!(wine_audio_routing_active(
            true,
            false,
            Some("hdmi"),
            None,
            None
        ));
        assert!(wine_audio_routing_active(
            true,
            false,
            None,
            Some("usb"),
            None
        ));
        assert!(wine_audio_routing_active(
            true,
            false,
            None,
            None,
            Some("peerparty.session=1 peerparty.slot=0")
        ));
    }

    #[test]
    fn unfiltered_restores_flag_after_panic() {
        assert!(!bypassed());
        let res = std::panic::catch_unwind(|| {
            unfiltered(|| {
                assert!(bypassed());
                panic!("simulated voice chat panic");
            });
        });
        assert!(res.is_err());
        assert!(
            !bypassed(),
            "UNFILTERED TLS flag must be restored even if closure unwinds"
        );

        // Nested unfiltered: inner panic restores outer `true`, outer exit restores `false`.
        unfiltered(|| {
            assert!(bypassed());
            let inner = std::panic::catch_unwind(|| {
                unfiltered(|| {
                    assert!(bypassed());
                    panic!("nested panic");
                });
            });
            assert!(inner.is_err());
            assert!(bypassed());
        });
        assert!(!bypassed());
    }
}
