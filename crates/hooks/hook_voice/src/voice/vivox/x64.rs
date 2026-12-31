//! Vivox voice chat (vivoxsdk.dll, under Unity's com.unity.services.vivox) on
//! PeerParty's LAN voice rooms (voice.rs).
//!
//! A game whose Unity Gaming Services sign-in is PeerParty's (ugs/) hands Vivox
//! PeerParty's unsigned token, which Vivox's servers refuse ("Access Token Malformed",
//! 20124), so the game's voice chat never connects. Here the Vivox core SDK's C API is
//! answered instead: requests, responses and events are the SDK's own structs, and a
//! channel is a LAN voice room (`vivox:<channel URI>`) between the copies that joined it.
//!
//! - Which calls: Unity's package calls VivoxNative.dll (SWIG wrappers), which calls
//!   vivoxsdk.dll. The functions VivoxNative reaches from the wrappers Unity uses are
//!   the ones taken over: `vx_initialize3`, `vx_uninitialize`, `vx_is_initialized`,
//!   `vx_issue_request*`, `vx_get_message`, the `destroy_*` / `vx_destroy_message`
//!   frees, and the `vx_req_*_create` of every request Unity issues. The real SDK is
//!   never initialized, so it opens no socket and no sound device. Everything else
//!   (version, error strings, default config) stays the SDK's own.
//! - Layouts: offsets of every field used are read from VivoxNative's own accessors
//!   (Unity Vivox 16.11.0, Vivox core 5.27.1): see `abi`. Enum values are the SDK's
//!   (`vx_get_*_string`).
//! - Memory: requests, responses and events are PeerParty's, on the process heap (the
//!   heap VivoxNative's runtime frees on), and freed a while after the game took them
//!   (Unity never frees a message: its delete is a no-op).
//! - Flow, as Unity's package expects it: a login is answered, then
//!   `login_state_change(logged_in)`; joining a channel is answered, then
//!   `media_stream_updated(connected)`, `text_stream_updated(connected)` when text was
//!   asked for, and the player's own `participant_added` (Unity's join completes once
//!   it has seen its own participant). Leaving ends with `session_removed`.
//! - Participants: each copy tells the room's other members its account name and display
//!   name (room data); they're reported with the URI Unity builds for an account,
//!   `sip:<account name>@<the channel's domain>`, so `VivoxParticipant.PlayerId` is the
//!   player's own UGS id. Speaking comes from voice.rs's speaking indicator.
//! - Positional channels (`confctl-d-...!p-<audible>-<conversational>-<rolloff>-<model>`):
//!   each copy sends its speaker position (`Set3DPosition`) to the room, at most every
//!   100 ms; each copy turns every speaker down by distance from its own listener with
//!   the channel's fade model (OpenAL's clamped inverse, linear and exponential
//!   distance models, which Vivox's three are), silent past the audible distance, and
//!   places them left or right of where its listener faces (Unity's axes; no panning
//!   when the game turns it off, which Unity sends as a facing equal to "up").
//! - Devices: Windows' microphones and speakers, listed as Vivox lists them ("Default
//!   System Device", "Default Communication Device", then each device by its endpoint
//!   id and name); the game's choice moves voice.rs's devices, and a change in
//!   Windows' devices is told as Vivox's hot-swap event, on which Unity lists them
//!   again. Voice starts on the system defaults, as Vivox does. Mute, transmission
//!   (all, one, no channel), channel volume, speaker level, mute-for-me and block lists
//!   apply.
//!
//! On when PeerParty answers the game's Unity sign-in (`ugs::wanted`), with
//! `PEERPARTY_VIVOX=1` always, off with `PEERPARTY_VIVOX=0` or `PEERPARTY_SKIP=vivox`.
//! Decided at the game's first Vivox call (never under the loader lock); until then,
//! and when off, every call goes to the real SDK.
//!
//! References: Unity's Vivox core reference (docs.unity.com/vivox-core, VxcRequests.h,
//! VxcResponses.h, VxcEvents.h) for what each request and event means; the public
//! com.unity.services.vivox package (16.11.0) for the order Unity expects and the
//! session sequence. No code was taken.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{LazyLock, OnceLock};
use std::time::Instant;

use peerparty_core::sync::traced::Mutex;

use crate::log;
use crate::net::{self, Front};
use crate::sys::pe::Export;
use crate::voice;

mod abi;
mod math;
mod session;
#[cfg(test)]
mod tests;

use abi::*;
use session::{FREE_AFTER, MAX_QUEUE_LEN, State, flush_ops, flush_sends, pump};

impl State {
    pub(super) fn push_queue(&mut self, out: Out) {
        while self.queue.len() >= MAX_QUEUE_LEN {
            if let Some(old) = self.queue.pop_front() {
                old.free();
            }
        }
        self.queue.push_back(out);
    }

    pub(super) fn extend_queue(&mut self, outs: impl IntoIterator<Item = Out>) {
        for out in outs {
            self.push_queue(out);
        }
    }

    pub(super) fn prune_taken(&mut self, now: Instant) {
        while self
            .taken
            .front()
            .is_some_and(|(t, _)| now.duration_since(*t) > FREE_AFTER)
        {
            if let Some((_, o)) = self.taken.pop_front() {
                o.free();
            }
        }
    }
}

/// Single source of truth for Vivox `vx_request_type` IDs, log names, and `vx_req_*_create` hooks.
macro_rules! vivox_requests {
    ($($c:ident = $id:expr => $fn:ident : $label:literal),* $(,)?) => {
        pub(super) mod req {
            $(pub(in super::super) const $c: i32 = $id;)*
        }
        fn request_name(kind: i32) -> std::borrow::Cow<'static, str> {
            match kind {
                $(req::$c => std::borrow::Cow::Borrowed($label),)*
                k => std::borrow::Cow::Owned(format!("type {k}")),
            }
        }
        $(
            crate::sys::ffi::ffi_fn! {
                unsafe extern "C" fn $fn(out: *mut usize) -> i32 {
                    // SAFETY: `out` is forwarded from the C caller to `create`, which checks null before writing.
                    unsafe { create(stringify!($fn), req::$c, out) }
                }
            }
        )*
        fn creator(name: &str) -> Option<usize> {
            match name {
                $(stringify!($fn) => Some($fn as *const () as usize),)*
                _ => None,
            }
        }
    };
}

vivox_requests! {
    CONNECTOR_CREATE = 1 => vx_req_connector_create_create : "connector_create",
    CONNECTOR_INITIATE_SHUTDOWN = 2 => vx_req_connector_initiate_shutdown_create : "connector_initiate_shutdown",
    ACCOUNT_LOGOUT = 4 => vx_req_account_logout_create : "account_logout",
    SESSIONGROUP_ADD_SESSION = 8 => vx_req_sessiongroup_add_session_create : "sessiongroup_add_session",
    SESSIONGROUP_REMOVE_SESSION = 9 => vx_req_sessiongroup_remove_session_create : "sessiongroup_remove_session",
    SESSIONGROUP_SET_TX_SESSION = 13 => vx_req_sessiongroup_set_tx_session_create : "sessiongroup_set_tx_session",
    SESSIONGROUP_SET_TX_ALL_SESSIONS = 14 => vx_req_sessiongroup_set_tx_all_sessions_create : "sessiongroup_set_tx_all_sessions",
    SESSIONGROUP_SET_TX_NO_SESSION = 15 => vx_req_sessiongroup_set_tx_no_session_create : "sessiongroup_set_tx_no_session",
    SESSION_SET_LOCAL_RENDER_VOLUME = 24 => vx_req_session_set_local_render_volume_create : "session_set_local_render_volume",
    SESSION_SET_PARTICIPANT_VOLUME_FOR_ME = 26 => vx_req_session_set_participant_volume_for_me_create : "session_set_participant_volume_for_me",
    SESSION_SET_PARTICIPANT_MUTE_FOR_ME = 27 => vx_req_session_set_participant_mute_for_me_create : "session_set_participant_mute_for_me",
    SESSION_SET_3D_POSITION = 28 => vx_req_session_set_3d_position_create : "session_set_3d_position",
    CONNECTOR_MUTE_LOCAL_MIC = 61 => vx_req_connector_mute_local_mic_create : "connector_mute_local_mic",
    CONNECTOR_MUTE_LOCAL_SPEAKER = 62 => vx_req_connector_mute_local_speaker_create : "connector_mute_local_speaker",
    AUX_GET_RENDER_DEVICES = 87 => vx_req_aux_get_render_devices_create : "aux_get_render_devices",
    AUX_GET_CAPTURE_DEVICES = 88 => vx_req_aux_get_capture_devices_create : "aux_get_capture_devices",
    AUX_SET_RENDER_DEVICE = 89 => vx_req_aux_set_render_device_create : "aux_set_render_device",
    AUX_SET_CAPTURE_DEVICE = 90 => vx_req_aux_set_capture_device_create : "aux_set_capture_device",
    AUX_SET_MIC_LEVEL = 93 => vx_req_aux_set_mic_level_create : "aux_set_mic_level",
    AUX_SET_SPEAKER_LEVEL = 94 => vx_req_aux_set_speaker_level_create : "aux_set_speaker_level",
    ACCOUNT_ANONYMOUS_LOGIN = 131 => vx_req_account_anonymous_login_create : "account_anonymous_login",
    ACCOUNT_CONTROL_COMMUNICATIONS = 136 => vx_req_account_control_communications_create : "account_control_communications",
}

static STATE: LazyLock<Mutex<State>> =
    LazyLock::new(|| Mutex::new("voice.vivox.x64.state", Default::default()));
/// Requests allocated by PeerParty's `vx_req_*_create` hooks that haven't yet been
/// handed to an `Out` response or freed via `destroy_req`. Only these may be passed to
/// `HeapFree(GetProcessHeap(), ...)`: unintercepted `vx_req_*_create` exports allocate
/// on the real Vivox DLL's own heap.
static OWNED_REQS: LazyLock<Mutex<HashSet<usize>>> =
    LazyLock::new(|| Mutex::new("voice.vivox.x64.owned_reqs", Default::default()));

fn alloc_req(kind: i32) -> usize {
    let p = heap_alloc(REQ_SIZE);
    if p != 0 {
        // SAFETY: `p` is a newly allocated zeroed `REQ_SIZE`-byte heap block.
        unsafe {
            wr_i32(p, MSG_TYPE, MSG_REQUEST);
            ((p + MSG_CREATE_TIME) as *mut u64)
                .write_unaligned(peerparty_hook_rt::util::time::unix_ms() as u64);
            wr_i32(p, REQ_TYPE, kind);
        }
        crate::sys::lock(&OWNED_REQS).insert(p);
    }
    p
}

fn take_owned_req(req: usize) -> bool {
    req != 0 && crate::sys::lock(&OWNED_REQS).remove(&req)
}

/// The real SDK's functions, by name (for when PeerParty doesn't answer).
static REAL: OnceLock<HashMap<String, usize>> = OnceLock::new();
static SDK_BASE: AtomicUsize = AtomicUsize::new(0);
static ACTIVE: OnceLock<bool> = OnceLock::new();
/// VivoxNative's imports of the SDK point here.
static IMPORTS_DONE: AtomicBool = AtomicBool::new(false);

fn real(name: &str) -> usize {
    REAL.get().and_then(|m| m.get(name).copied()).unwrap_or(0)
}

/// Whether PeerParty answers Vivox in this game (decided once, at the first call).
fn active() -> bool {
    *ACTIVE.get_or_init(|| {
        let on = net::enabled()
            && !net::skip("vivox")
            && match crate::config::HookConfig::global().sdk.vivox {
                Some(on) => on,
                None => crate::ugs::wanted(),
            };
        if on {
            log!("vivox: PeerParty answers the game's Vivox voice chat (LAN voice rooms)");
        } else {
            log!("vivox: left to the real Vivox SDK (PeerParty doesn't answer this game's Unity sign-in)");
        }
        on
    })
}

/// vivoxsdk.dll loaded: its functions come to PeerParty (decided per call later).
pub fn attach(base: usize, module_name: &str, exports: &[Export]) -> HashSet<usize> {
    let _ = REAL.set(
        exports
            .iter()
            .map(|e| (e.name.clone(), e.addr as usize))
            .collect(),
    );
    SDK_BASE.store(base, Ordering::Relaxed);
    crate::swap::register(base, module_name, resolve);
    log!(
        "vivox: {module_name} found; its voice calls come to PeerParty once the game starts Vivox"
    );
    // The SDK's own code is never patched: its exports are taken over by name only.
    exports.iter().map(|e| e.addr as usize).collect()
}

/// A GetProcAddress from the game: VivoxNative is loaded and bound by then, so its
/// imports of the SDK can be pointed here.
pub fn looked_up(module: usize) {
    let _ = module;
    static LAST: Mutex<Option<Instant>> = Mutex::new("voice.vivox.x64.last", None);
    crate::voice::debounced_patch_imports(&IMPORTS_DONE, &SDK_BASE, &LAST);
}

// ---- the exports ----

type Fn0 = unsafe extern "C" fn() -> i32;
type Fn1 = unsafe extern "C" fn(usize) -> i32;
type Fn2 = unsafe extern "C" fn(usize, usize) -> i32;

/// # Safety
///
/// The real SDK export named `name` must have signature `Fn0`.
unsafe fn call0(name: &str) -> i32 {
    match real(name) {
        0 => E_NOT_INITIALIZED,
        // SAFETY: Caller guarantees the resolved real export matches signature `Fn0`.
        f => unsafe { std::mem::transmute::<usize, Fn0>(f)() },
    }
}

/// # Safety
///
/// The real SDK export named `name` must have signature `Fn1` and `a` must be valid for it.
unsafe fn call1(name: &str, a: usize) -> i32 {
    match real(name) {
        0 => E_NOT_INITIALIZED,
        // SAFETY: Caller guarantees the resolved real export matches signature `Fn1`.
        f => unsafe { std::mem::transmute::<usize, Fn1>(f)(a) },
    }
}

/// # Safety
///
/// The real SDK export named `name` must have signature `Fn2` and `a`/`b` must be valid for it.
unsafe fn call2(name: &str, a: usize, b: usize) -> i32 {
    match real(name) {
        0 => E_NOT_INITIALIZED,
        // SAFETY: Caller guarantees the resolved real export matches signature `Fn2`.
        f => unsafe { std::mem::transmute::<usize, Fn2>(f)(a, b) },
    }
}

fn free_if_owned(msg: usize) -> i32 {
    if take_owned_req(msg) {
        heap_free(msg);
    }
    E_SUCCESS
}

macro_rules! vivox_exports {
    ($($f:ident($($arg:ident : $ty:ty),*) -> $ret:ty => $call:ident($($fwd:expr),*) $body:block)*) => {
        $(
            crate::sys::ffi::ffi_fn! {
                unsafe extern "C" fn $f($($arg: $ty),*) -> $ret {
                    if !active() {
                        // SAFETY: Forwarding unchanged arguments to the real SDK export matching `$f`.
                        return unsafe { $call(stringify!($f) $(, $fwd)*) };
                    }
                    $body
                }
            }
        )*
        fn resolve(name: &str) -> Option<usize> {
            match name {
                $(stringify!($f) => Some($f as *const () as usize),)*
                _ => creator(name),
            }
        }
    };
}

vivox_exports! {
    vx_initialize3(config: usize, size: usize) -> i32 => call2(config, size) {
        let mut s = crate::voice::lock_sdk(&STATE, "voice.vivox.x64.state");
        if s.initialized {
            return E_ALREADY_INITIALIZED;
        }
        s.initialized = true;
        net::subscribe(Front::Vivox);
        // Vivox starts on the system's default devices (Unity's package assumes so).
        voice::choose_device(false, voice::Choice::System);
        voice::choose_device(true, voice::Choice::System);
        voice::watch_devices();
        log!("vivox: initialized (PeerParty's)");
        E_SUCCESS
    }
    vx_uninitialize() -> i32 => call0() {
        let mut s = crate::voice::lock_sdk(&STATE, "voice.vivox.x64.state");
        if !s.initialized {
            return E_NOT_INITIALIZED;
        }
        let rooms_to_leave: Vec<String> = s
            .sessions
            .values()
            .map(|sess| sess.room.clone())
            .collect();
        let queued: Vec<Out> = s.queue.drain(..).collect();
        let taken: Vec<Out> = s.taken.drain(..).map(|(_, o)| o).collect();
        *s = State::default();
        drop(s);
        if let Some(lan) = net::lan() {
            for room in rooms_to_leave {
                voice::leave(lan, &room);
            }
        }
        for o in queued.into_iter().chain(taken) {
            o.free();
        }
        log!("vivox: uninitialized");
        E_SUCCESS
    }
    vx_is_initialized() -> i32 => call0() { crate::voice::lock_sdk(&STATE, "voice.vivox.x64.state").initialized as i32 }
    vx_issue_request(req: usize) -> i32 => call1(req) { issue(req) }
    vx_issue_request2(req: usize) -> i32 => call1(req) { issue(req) }
    vx_issue_request3(req: usize, count: *mut i32) -> i32 => call2(req, count as usize) {
        if !count.is_null() && !crate::sys::win::writable(count as usize, size_of::<i32>()) {
            return E_INVALID_ARGUMENT;
        }
        let r = issue(req);
        if !count.is_null() {
            // SAFETY: `count` was verified non-null and writable for `size_of::<i32>()` bytes.
            unsafe {
                count.write_unaligned(
                    crate::voice::lock_sdk(&STATE, "voice.vivox.x64.state")
                        .queue
                        .len() as i32,
                );
            }
        }
        r
    }
    vx_get_message(out: *mut usize) -> i32 => call1(out as usize) {
        if out.is_null() || !crate::sys::win::writable(out as usize, size_of::<usize>()) {
            return E_INVALID_ARGUMENT;
        }
        let (initialized, need_pump) = {
            let s = crate::voice::lock_sdk(&STATE, "voice.vivox.x64.state");
            (s.initialized, s.queue.is_empty())
        };
        if !initialized {
            return E_NOT_INITIALIZED;
        }
        if need_pump {
            let lan = net::lan();
            if let Some(lan) = lan {
                for ev in net::take(Front::Vivox) {
                    voice::on_event(lan, &ev);
                }
                voice::pump(lan);
                let pending_sends = {
                    let mut s = crate::voice::lock_sdk(&STATE, "voice.vivox.x64.state");
                    if !s.initialized {
                        return E_NOT_INITIALIZED;
                    }
                    pump(&mut s)
                };
                flush_sends(Some(lan), pending_sends);
            }
        }
        let mut s = crate::voice::lock_sdk(&STATE, "voice.vivox.x64.state");
        if !s.initialized {
            return E_NOT_INITIALIZED;
        }
        let now = Instant::now();
        s.prune_taken(now);
        match s.queue.pop_front() {
            Some(o) => {
                // SAFETY: `out` was verified non-null and writable for `size_of::<usize>()` bytes.
                unsafe { out.write_unaligned(o.p) };
                s.taken.push_back((now, o));
                GET_MESSAGE_AVAILABLE
            }
            None => {
                // SAFETY: `out` was verified non-null and writable for `size_of::<usize>()` bytes.
                unsafe { out.write_unaligned(0) };
                GET_MESSAGE_NO_MESSAGE
            }
        }
    }
    // Messages are freed on PeerParty's schedule (see `FREE_AFTER`), whoever asks; an
    // unissued request PeerParty allocated is freed here so it doesn't leak.
    vx_destroy_message(msg: usize) -> i32 => call1(msg) { free_if_owned(msg) }
    destroy_req(req: usize) -> i32 => call1(req) { free_if_owned(req) }
    destroy_resp(resp: usize) -> i32 => call1(resp) { E_SUCCESS }
    destroy_evt(evt: usize) -> i32 => call1(evt) { E_SUCCESS }
}

/// # Safety
///
/// `out` must be null or writable for a `usize` pointer.
unsafe fn create(name: &str, kind: i32, out: *mut usize) -> i32 {
    if !active() {
        // SAFETY: Forwarding unchanged `out` pointer to the real SDK creator `name`.
        return unsafe { call1(name, out as usize) };
    }
    if out.is_null() || !crate::sys::win::writable(out as usize, size_of::<usize>()) {
        return E_INVALID_ARGUMENT;
    }
    let p = alloc_req(kind);
    if p == 0 {
        return abi::E_INVALID_ARGUMENT;
    }
    // SAFETY: `out` was verified non-null and writable for `size_of::<usize>()` bytes.
    unsafe { out.write_unaligned(p) };
    E_SUCCESS
}

// ---- requests ----

fn req_min_size(kind: i32) -> usize {
    match kind {
        req::CONNECTOR_CREATE => CONNECTOR_CREATE_HANDLE + size_of::<usize>(),
        req::ACCOUNT_ANONYMOUS_LOGIN => LOGIN_ACCT_NAME + size_of::<usize>(),
        req::ACCOUNT_LOGOUT => LOGOUT_ACCOUNT_HANDLE + size_of::<usize>(),
        req::SESSIONGROUP_ADD_SESSION => ADD_ACCOUNT + size_of::<usize>(),
        req::SESSIONGROUP_REMOVE_SESSION => REMOVE_SESSION + size_of::<usize>(),
        req::SESSIONGROUP_SET_TX_SESSION => TX_SESSION + size_of::<usize>(),
        req::SESSION_SET_LOCAL_RENDER_VOLUME => RENDER_VOLUME + size_of::<i32>(),
        req::SESSION_SET_PARTICIPANT_VOLUME_FOR_ME => VOLUME_FOR_ME_VOLUME + size_of::<i32>(),
        req::SESSION_SET_PARTICIPANT_MUTE_FOR_ME => MUTE_FOR_ME_MUTE + size_of::<i32>(),
        req::SESSION_SET_3D_POSITION => POS_LISTENER_UP + 24,
        req::CONNECTOR_MUTE_LOCAL_MIC | req::CONNECTOR_MUTE_LOCAL_SPEAKER => {
            MUTE_LEVEL + size_of::<i32>()
        }
        req::AUX_SET_RENDER_DEVICE | req::AUX_SET_CAPTURE_DEVICE => {
            DEVICE_SPECIFIER + size_of::<usize>()
        }
        req::AUX_SET_SPEAKER_LEVEL => LEVEL + size_of::<i32>(),
        req::ACCOUNT_CONTROL_COMMUNICATIONS => COMMS_USER_URIS + size_of::<usize>(),
        _ => REQ_TYPE + size_of::<i32>(),
    }
}

fn issue(req: usize) -> i32 {
    if req == 0 || !crate::sys::read::readable(req, REQ_TYPE + size_of::<i32>()) {
        return E_INVALID_ARGUMENT;
    }
    if !crate::voice::lock_sdk(&STATE, "voice.vivox.x64.state").initialized {
        return E_NOT_INITIALIZED;
    }
    // SAFETY: `req` was checked non-null and readable for `REQ_TYPE + size_of::<i32>()` bytes.
    let kind = unsafe { rd_i32(req, REQ_TYPE) };
    if !crate::sys::read::readable(req, req_min_size(kind)) {
        return E_INVALID_ARGUMENT;
    }
    crate::log::throttled_key(("vivox request", &kind), 3, |n| {
        log!("vivox request {} n={n}", request_name(kind));
    });
    // Fetch device snapshot/choice outside `STATE` so FIRST_SNAPSHOT wait never stalls other calls.
    let dev = match kind {
        req::AUX_GET_CAPTURE_DEVICES | req::AUX_GET_RENDER_DEVICES => {
            let output = kind == req::AUX_GET_RENDER_DEVICES;
            Some((voice::snapshot(), voice::chosen(output)))
        }
        req::AUX_SET_CAPTURE_DEVICE | req::AUX_SET_RENDER_DEVICE => {
            let output = kind == req::AUX_SET_RENDER_DEVICE;
            // SAFETY: `req` was checked readable for `req_min_size(kind)` above.
            let choice = math::choice_of(&unsafe { rd_str(req, DEVICE_SPECIFIER) });
            let snap = voice::snapshot();
            voice::choose_device(output, choice.clone());
            Some((snap, choice))
        }
        _ => None,
    };
    let mut s = crate::voice::lock_sdk(&STATE, "voice.vivox.x64.state");
    if !s.initialized {
        return E_NOT_INITIALIZED;
    }
    s.prune_taken(Instant::now());
    let (outs, ops) = s.handle(req, kind, dev);
    s.extend_queue(outs);
    drop(s);
    flush_ops(net::lan(), ops);
    E_SUCCESS
}
