//! The game's libcurl, wherever it is: XCurl.dll (the GDK's), a DLL that exports
//! `curl_easy_setopt` (libcurl.dll and the like), or a copy linked into one of the game's
//! own modules, found by the patterns the player lists in its hooks file
//! (config/hooks.rs). `curl_easy_setopt`, `curl_easy_cleanup` and `curl_easy_reset` are
//! hooked, for two things:
//!
//! - tls.rs: a request to a host PeerParty answers itself accepts PeerParty's
//!   certificate, and only it. A curl with its own TLS never asks crypt32, so without
//!   this a lookup redirected to PeerParty's HTTPS server ends in a failed certificate
//!   check. XCurl runs on WinHTTP, whose check crypt32 makes: it needs none of this.
//! - The trace, with `PEERPARTY_HTTP_TRACE=1` (or `PEERPARTY_XBL_TRACE=1`): each request
//!   to a service PeerParty stands in for (net/dns.rs `is_service_host`, and every
//!   `*.xboxlive.com` host) is logged once it's done, with its full URL and its request
//!   and response bodies (up to 4 KB each). Other hosts are never logged: their bodies
//!   are the game's business (sign-in tokens, analytics) and would bury the rest. The
//!   bodies flow through the read and write callbacks the game sets
//!   (CURLOPT_READFUNCTION / WRITEFUNCTION), so those are wrapped: once a handle has
//!   both a callback and its data pointer, curl is given our wrapper and a slot of ours
//!   that names the game's pair. Headers (tokens) are never logged.
//!
//! XCurl is hooked only for the trace: a game failed to load its first map with those
//! hooks (and xboxlive/winhttp.rs's) always on. Any other curl is hooked whenever
//! PeerParty runs (`PEERPARTY_SKIP=curl` turns that off), its bodies only wrapped for
//! the trace. A path to an Xbox Live host may name the player making it
//! (xboxlive/mod.rs `own_xuid_in`).
//! With the RallyHere layer in official mode (rallyhere/harvest.rs), the bodies are also
//! wrapped without the trace, and the answer of a call to one of the title's routes that
//! hold title data is kept (up to `CurlHostHooks::harvest_max_body`, other calls' bodies
//! not at all) and handed to the harvest once the call is over: at `curl_easy_cleanup`,
//! at `curl_easy_reset`, or when the handle, used again, is given its next URL or method.
//! curl's status code isn't read; the harvest goes by the body's shape.

pub mod auto;
mod hooks;
pub mod tls;
mod trace;

pub(crate) use hooks::{CurlHostHooks, register_host_hooks};
pub(crate) use trace::split_url;

use peerparty_core::sync::traced;
use std::ffi::CString;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, OnceLock};

use crate::config::hooks::{Function, ModuleHooks};
use crate::log;
use crate::sys::detour::{Armed, DetourSlot};
use crate::sys::pe::Export;
use crate::sys::scan::{self, Found};
#[cfg(test)]
use trace::{Call, checked_slice_len, original, traced, try_reserve_slot, write_wrap};
use trace::{Calls, KEEP, Slot, body_option, custom_method, finish, host_of, new_calls, new_slot};

// curl/curl.h option numbers: LONG = 0, OBJECTPOINT = 10000, FUNCTIONPOINT = 20000.
const OPT_WRITEDATA: u32 = 10001;
const OPT_URL: u32 = 10002;
const OPT_READDATA: u32 = 10009;
const OPT_POSTFIELDS: u32 = 10015;
const OPT_CUSTOMREQUEST: u32 = 10036;
const OPT_COPYPOSTFIELDS: u32 = 10165;
const OPT_UPLOAD: u32 = 46;
const OPT_POST: u32 = 47;
const OPT_NOBODY: u32 = 44;
const OPT_HTTPGET: u32 = 80;
const OPT_WRITEFUNCTION: u32 = 20011;
const OPT_READFUNCTION: u32 = 20012;
/// A URL given as a `CURLU` handle: its host can't be read here.
const OPT_CURLU: u32 = 10282;

/// CURLE_BAD_FUNCTION_ARGUMENT.
const BAD_ARGUMENT: u32 = 43;

/// The longest URL read from the game.
const URL_MAX: usize = 8192;

/// `curl_easy_setopt(handle, option, ...)`: one argument after the option. It is taken
/// and passed on as two pointer-sized ones: a `curl_off_t` option (30000 and up) passes
/// 64 bits, two stack slots on x86, and the second must reach curl too. On x64 the
/// spare one is a register curl doesn't read.
type SetOpt = unsafe extern "C" fn(usize, u32, usize, usize) -> u32;
type Cleanup = unsafe extern "C" fn(usize);
/// `size_t (*)(char *buffer, size_t size, size_t nitems, void *userdata)`.
type DataFn = unsafe extern "C" fn(*mut u8, usize, usize, usize) -> usize;

/// Which curl a copy is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// XCurl.dll: traced only.
    XCurl,
    /// A DLL that exports curl's functions.
    Library,
    /// Found by patterns in a module that doesn't export them.
    Listed,
}

/// One curl in the process: its hooks, each calling the original through its own slot.
struct Copy {
    occupied: AtomicBool,
    what: OnceLock<(Kind, String)>,
    setopt: DetourSlot<SetOpt>,
    cleanup: DetourSlot<Cleanup>,
    reset: DetourSlot<Cleanup>,
}

impl Copy {
    const fn new() -> Copy {
        Copy {
            occupied: AtomicBool::new(false),
            what: OnceLock::new(),
            setopt: DetourSlot::new(),
            cleanup: DetourSlot::new(),
            reset: DetourSlot::new(),
        }
    }

    fn kind(&self) -> Option<Kind> {
        self.what.get().map(|(k, _)| *k)
    }

    fn label(&self) -> &str {
        self.what.get().map_or("curl", |(_, l)| l.as_str())
    }

    fn can_reclaim(&self) -> bool {
        self.what.get().is_none()
            && !self.cleanup.is_armed()
            && !self.reset.is_armed()
            && !self.setopt.is_armed()
    }
}

/// The copies a process may have hooked at once; a game has one or two.
const COPIES_MAX: usize = 4;
/// The detours, one set per copy (each knows its copy by its index).
const SETOPTS: [SetOpt; COPIES_MAX] = [setopt::<0>, setopt::<1>, setopt::<2>, setopt::<3>];
const CLEANUPS: [Cleanup; COPIES_MAX] = [cleanup::<0>, cleanup::<1>, cleanup::<2>, cleanup::<3>];
const RESETS: [Cleanup; COPIES_MAX] = [reset::<0>, reset::<1>, reset::<2>, reset::<3>];

fn new_tls() -> traced::Mutex<tls::Handles> {
    traced::Mutex::new("curl.tls", Default::default())
}

/// Consolidated runtime state for hooked libcurl/XCurl copies, tracing, and TLS pinning.
///
/// Lock discipline: `hooked` (`curl.hooked`), `calls` (`curl.calls`), and `tls`
/// (`curl.tls`) are independent leaf mutexes; never hold any of them across libcurl
/// detours or nested calls.
struct CurlState {
    copies: [Copy; COPIES_MAX],
    /// Every function address hooked here: one found twice (exported and listed) is
    /// hooked once.
    hooked: traced::Mutex<Vec<usize>>,
    calls: LazyLock<traced::Mutex<Calls>>,
    tls: LazyLock<traced::Mutex<tls::Handles>>,
}

impl CurlState {
    const fn new() -> Self {
        Self {
            copies: [const { Copy::new() }; COPIES_MAX],
            hooked: traced::Mutex::new("curl.hooked", Vec::new()),
            calls: LazyLock::new(new_calls),
            tls: LazyLock::new(new_tls),
        }
    }

    fn try_claim_copy(&self) -> Option<usize> {
        self.copies.iter().position(|c| {
            c.occupied
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        })
    }
}

static STATE: CurlState = CurlState::new();

/// Whether the game's calls are traced (curl's here, WinHTTP's in xboxlive/winhttp.rs).
pub fn trace() -> bool {
    let c = crate::config::HookConfig::global();
    c.log.http_trace || c.log.xbl_trace || c.log.shift_trace
}

/// Whether a curl other than XCurl is hooked in this game.
pub fn enabled() -> bool {
    crate::net::enabled() && !crate::net::skip("curl")
}

/// Whether XCurl's calls are traced here (xboxlive/winhttp.rs then leaves them to this module).
pub fn xcurl_traced() -> bool {
    STATE.copies.iter().any(|c| {
        c.occupied.load(Ordering::Acquire) && c.kind() == Some(Kind::XCurl) && c.setopt.is_armed()
    })
}

fn export(exports: &[Export], name: &str) -> usize {
    exports
        .iter()
        .find(|e| e.name == name)
        .map_or(0, |e| e.addr as usize)
}

/// XCurl.dll loaded (watch/mod.rs). The number of functions hooked.
pub fn attach_xcurl(module: &str, exports: &[Export]) -> usize {
    let f = |n| export(exports, n);
    install(
        Kind::XCurl,
        module,
        f("curl_easy_setopt"),
        f("curl_easy_cleanup"),
        f("curl_easy_reset"),
        false,
    )
}

/// A DLL that exports `curl_easy_setopt` loaded (watch/mod.rs). The number hooked.
pub fn attach_library(module: &str, exports: &[Export]) -> usize {
    let f = |n| export(exports, n);
    install(
        Kind::Library,
        module,
        f("curl_easy_setopt"),
        f("curl_easy_cleanup"),
        f("curl_easy_reset"),
        false,
    )
}

/// How long a module with a hooks file is searched again for what it didn't
/// show at load: a packed exe unpacks its code once it starts.
const RETRY_FOR: std::time::Duration = std::time::Duration::from_secs(60);
const RETRY_EVERY: std::time::Duration = std::time::Duration::from_millis(500);

/// A module with a hooks file entry for its build loaded (watch/mod.rs): its functions are found by
/// their patterns and hooked. When `curl_easy_setopt` or `curl_easy_cleanup` isn't
/// there yet, the search goes on for a while in the background.
pub fn attach_listed(base: usize, module: &str, hooks: ModuleHooks) {
    if hooks.patterns(Function::CurlEasySetopt).is_empty() {
        log!("curl {module}: the hooks file lists no curl_easy_setopt_patterns; nothing hooked");
        return;
    }
    if install_listed(base, module, &hooks, false, true) {
        return;
    }
    log!(
        "curl {module}: not found yet; searching again for {}s (a packed module unpacks as it starts)",
        RETRY_FOR.as_secs()
    );
    let name = module.to_string();
    let started = std::thread::Builder::new()
        .name("peerparty-curl-scan".into())
        .spawn(move || {
            let module = name;
            let until = std::time::Instant::now() + RETRY_FOR;
            while std::time::Instant::now() < until {
                std::thread::sleep(RETRY_EVERY);
                if crate::sys::win::module_of(base) != base {
                    log!("curl {module}: module unloaded; stopped searching");
                    return;
                }
                if install_listed(base, &module, &hooks, true, false) {
                    return;
                }
            }
            if !install_listed(base, &module, &hooks, true, true) {
                log!("curl {module}: gave up searching; its curl isn't hooked");
            }
        });
    if let Err(e) = started {
        log!("curl {module}: no thread to search again: {e}");
    }
}

/// Finds the listed functions and hooks them once setopt and cleanup are both found.
/// False to search again later. `report`: log each pattern's outcome.
fn install_listed(
    base: usize,
    module: &str,
    hooks: &ModuleHooks,
    late: bool,
    report: bool,
) -> bool {
    let find = |f: Function| -> Option<usize> {
        let patterns = hooks.patterns(f);
        for (i, p) in patterns.iter().enumerate() {
            match scan::find(base, p) {
                Found::At(at) => {
                    log!(
                        "curl {module}: {} at +{:#x} (pattern {})",
                        f.name(),
                        at - base,
                        i + 1
                    );
                    return Some(at);
                }
                Found::Many(n) if report => log!(
                    "curl {module}: {} pattern {} matches {n} places; not used",
                    f.name(),
                    i + 1
                ),
                Found::Nowhere if report => log!(
                    "curl {module}: {} pattern {} matches nowhere",
                    f.name(),
                    i + 1
                ),
                _ => {}
            }
        }
        None
    };
    let (Some(setopt), Some(cleanup)) = (
        find(Function::CurlEasySetopt),
        find(Function::CurlEasyCleanup),
    ) else {
        if report && hooks.patterns(Function::CurlEasyCleanup).is_empty() {
            log!(
                "curl {module}: the hooks file lists no curl_easy_cleanup_patterns: curl_easy_setopt alone isn't hooked (a handle's address comes back after cleanup)"
            );
        }
        return false;
    };
    let reset = if hooks.patterns(Function::CurlEasyReset).is_empty() {
        None
    } else {
        find(Function::CurlEasyReset)
    };
    install(
        Kind::Listed,
        module,
        setopt,
        cleanup,
        reset.unwrap_or(0),
        late,
    );
    true
}

/// Hooks one curl's functions; `late`: found after the game started, so its other
/// threads are held while each is patched. The number hooked.
fn install(
    kind: Kind,
    module: &str,
    setopt: usize,
    cleanup: usize,
    reset: usize,
    late: bool,
) -> usize {
    if setopt == 0 {
        log!("curl {module}: no curl_easy_setopt");
        return 0;
    }
    // The handle state is keyed by address: without cleanup's hook a new handle at an
    // old one's address would inherit its settings.
    if cleanup == 0 {
        log!("curl {module}: no curl_easy_cleanup; not hooked");
        return 0;
    }
    {
        let mut hooked = crate::sys::lock(&STATE.hooked);
        if hooked.contains(&setopt) {
            log!("curl {module}: this curl is hooked already");
            return 0;
        }
        hooked.extend([setopt, cleanup, reset].into_iter().filter(|a| *a != 0));
    }
    let Some(i) = STATE.try_claim_copy() else {
        crate::sys::lock(&STATE.hooked).retain(|a| *a != setopt && *a != cleanup && *a != reset);
        log!("curl {module}: more than {COPIES_MAX} copies of curl; not hooked");
        return 0;
    };
    let release_hooked = || {
        crate::sys::lock(&STATE.hooked).retain(|a| *a != setopt && *a != cleanup && *a != reset);
    };
    let (Some(copy), Some(&cleanup_d), Some(&reset_d), Some(&setopt_d)) = (
        STATE.copies.get(i),
        CLEANUPS.get(i),
        RESETS.get(i),
        SETOPTS.get(i),
    ) else {
        release_hooked();
        return 0;
    };
    // Probe `setopt` and `cleanup` before populating write-once `OnceLock` slots
    // (`what`, `cleanup`, `reset`, `setopt`) so prologue-incompatible targets don't
    // permanently poison or mislabel this slot.
    let probe_err = {
        let _g = crate::sys::hook::hook_lock();
        // SAFETY: `setopt` is a resolved `curl_easy_setopt` address matching `SetOpt`.
        let setopt_target: SetOpt = unsafe { std::mem::transmute(setopt) };
        // SAFETY: `hook_lock()` is held and `setopt_target`/`setopt_d` share the `SetOpt` signature.
        let setopt_probe = unsafe { crate::sys::detour::create(setopt_target, setopt_d) };
        if let Err(e) = setopt_probe {
            Some(("curl_easy_setopt", e))
        } else {
            drop(setopt_probe);
            // SAFETY: `cleanup` is a resolved `curl_easy_cleanup` address matching `Cleanup`.
            let cleanup_target: Cleanup = unsafe { std::mem::transmute(cleanup) };
            // SAFETY: `hook_lock()` is held and `cleanup_target`/`cleanup_d` share the `Cleanup` signature.
            unsafe { crate::sys::detour::create(cleanup_target, cleanup_d) }
                .err()
                .map(|e| ("curl_easy_cleanup", e))
        }
    };
    if let Some((label, e)) = probe_err {
        release_hooked();
        copy.occupied.store(false, Ordering::Release);
        log!("curl {module}: {label} couldn't be hooked ({e}); slot reclaimed");
        return 0;
    }
    let _ = copy.what.set((kind, module.to_string()));
    let arm = |slot: &DetourSlot<Cleanup>, at: usize, detour: Cleanup, label: &str| {
        // SAFETY: Caller supplies a resolved libcurl function address matching `Cleanup`.
        unsafe { slot.try_arm_at(at, detour, "curl", label, late) == Armed::Hooked }
    };
    // Cleanup and reset first: by the time setopt notes a handle, its end is seen too.
    if !arm(&copy.cleanup, cleanup, cleanup_d, "curl_easy_cleanup") {
        release_hooked();
        if copy.can_reclaim() {
            copy.occupied.store(false, Ordering::Release);
        }
        log!("curl {module}: curl_easy_cleanup couldn't be hooked; curl_easy_setopt left alone");
        return 0;
    }
    let reset_armed = arm(&copy.reset, reset, reset_d, "curl_easy_reset");
    // SAFETY: `setopt` is a resolved `curl_easy_setopt` address matching `SetOpt`.
    let setopt_armed = unsafe {
        copy.setopt
            .try_arm_at(setopt, setopt_d, "curl", "curl_easy_setopt", late)
    } == Armed::Hooked;
    if !setopt_armed {
        {
            let _g = crate::sys::hook::hook_lock();
            if let Some(h) = copy.cleanup.get() {
                // SAFETY: `hook_lock()` is held and `h` was just armed by this install call.
                let _ = unsafe { h.disable() };
            }
            if reset_armed && let Some(h) = copy.reset.get() {
                // SAFETY: `hook_lock()` is held and `h` was just armed by this install call.
                let _ = unsafe { h.disable() };
            }
        }
        release_hooked();
        // Only reclaim when no write-once `OnceLock` field on this `Copy` was populated.
        if copy.can_reclaim() {
            copy.occupied.store(false, Ordering::Release);
        }
        log!("curl {module}: curl_easy_setopt couldn't be hooked; rolled back cleanup/reset hooks");
        return 0;
    }
    let n = 2 + usize::from(reset_armed);
    let what = match kind {
        Kind::XCurl => "its calls are traced",
        _ if trace() => "PeerParty's hosts take PeerParty's certificate; calls traced",
        _ => "PeerParty's hosts take PeerParty's certificate",
    };
    log!("curl {module} hooked {n} ({what})");
    n
}

#[cfg(test)]
pub(super) fn is_xbox(url: &str) -> bool {
    host_of(url).ends_with(".xboxlive.com")
}

unsafe extern "C" fn setopt<const I: usize>(
    h: usize,
    option: u32,
    value: usize,
    high: usize,
) -> u32 {
    // SAFETY: Caller invokes `curl_easy_setopt` with valid curl handle and option arguments.
    crate::sys::ffi::catch_ffi(BAD_ARGUMENT, || unsafe {
        setopt_inner::<I>(h, option, value, high)
    })
}

/// # Safety
/// Must be invoked with a valid libcurl handle and option argument matching `option`.
unsafe fn setopt_inner<const I: usize>(h: usize, option: u32, value: usize, high: usize) -> u32 {
    let Some((copy, hook)) = STATE.copies.get(I).and_then(|c| Some((c, c.setopt.get()?))) else {
        return BAD_ARGUMENT;
    };
    let kind = copy.kind().unwrap_or(Kind::XCurl);
    let mut value = value;
    // A replacement for a string option, kept alive until curl has copied it.
    let mut text_value = None;
    let url = (option == OPT_URL && value != 0)
        .then(|| crate::sys::read::utf8(value, URL_MAX).unwrap_or_default());
    if let Some(u) = &url {
        hooks::inspect_url(u);
    }
    let body_opt = matches!(
        option,
        OPT_READFUNCTION | OPT_WRITEFUNCTION | OPT_READDATA | OPT_WRITEDATA
    );
    let harvesting = (url.is_some() || body_opt) && hooks::harvest_active();
    let watched = harvesting
        && url
            .as_deref()
            .is_some_and(|u| hooks::harvest_watches(&host_of(u), split_url(u).1));
    if kind != Kind::XCurl {
        if let Some(url) = &url {
            certificates(copy, h, url);
        } else if option == OPT_URL {
            certificates(copy, h, "");
        } else if tls::is_option(option) {
            let text = (option == tls::OPT_PINNEDPUBLICKEY && value != 0)
                .then(|| crate::sys::read::utf8(value, URL_MAX).and_then(|t| CString::new(t).ok()))
                .flatten();
            let pin_fn = hooks::curl_pin_fn();
            if let Some(v) = crate::sys::lock(&STATE.tls).set(h, option, value, text, pin_fn) {
                value = v.arg();
                text_value = Some(v);
            }
        } else if option == OPT_CURLU && value != 0 {
            certificates(copy, h, "");
            crate::log::throttled_key(("curl curlu", copy.label()), 1, |_| {
                log!(
                    "gap: curl {}: a URL given as CURLOPT_CURLU; its host isn't read, so its certificate is left to curl",
                    copy.label()
                );
            });
        }
    }
    let mut also = None;
    let mut over = None;
    {
        let mut calls = crate::sys::lock(&STATE.calls);
        let c = &mut *calls;
        match option {
            OPT_URL if value != 0 => {
                let call = c.entry_bounded(h);
                over = call.next();
                call.url = url.unwrap_or_default();
                call.harvest = watched;
            }
            OPT_POSTFIELDS | OPT_COPYPOSTFIELDS if value != 0 => {
                let call = c.entry_bounded(h);
                over = call.next();
                call.base = "POST";
            }
            OPT_CUSTOMREQUEST | OPT_POST | OPT_UPLOAD | OPT_NOBODY | OPT_HTTPGET => {
                let call = c.entry_bounded(h);
                over = call.next();
                let on = value != 0;
                match option {
                    // NULL: back to the method the other options make.
                    OPT_CUSTOMREQUEST => call.custom = on.then(|| custom_method(value)),
                    OPT_HTTPGET if on => call.base = "",
                    OPT_HTTPGET => {}
                    _ => {
                        let m = match option {
                            OPT_POST => "POST",
                            OPT_UPLOAD => "PUT",
                            _ => "HEAD",
                        };
                        if on {
                            call.base = m;
                        } else if call.base == m {
                            call.base = "";
                        }
                    }
                }
            }
            _ if body_opt
                && (harvesting || trace())
                && (c.slots.len() < KEEP || c.slots.contains_key(&h)) =>
            {
                let slot: Option<&'static Slot> = match c.slots.entry(h) {
                    std::collections::hash_map::Entry::Occupied(e) => Some(*e.get()),
                    std::collections::hash_map::Entry::Vacant(e) => {
                        new_slot(h).map(|s| *e.insert(s))
                    }
                };
                if let Some(slot) = slot {
                    let write = matches!(option, OPT_WRITEFUNCTION | OPT_WRITEDATA);
                    let func = matches!(option, OPT_READFUNCTION | OPT_WRITEFUNCTION);
                    (value, also) = body_option(slot, write, func, value);
                }
            }
            _ => {}
        }
    }
    if let Some(call) = over {
        finish(copy, kind, call);
    }
    if let Some((opt, v, false)) = also {
        // SAFETY: `hook` is the real `curl_easy_setopt` and `(opt, v)` is a valid paired option.
        unsafe { hook.call(h, opt, v, 0) };
    }
    // SAFETY: `hook` is the real `curl_easy_setopt` forwarding caller's arguments (with any replacement value kept alive in `text_value`).
    let result = unsafe { hook.call(h, option, value, high) };
    if let Some((opt, v, true)) = also {
        // SAFETY: `hook` is the real `curl_easy_setopt` and `(opt, v)` is a valid paired option.
        unsafe { hook.call(h, opt, v, 0) };
    }
    drop(text_value);
    result
}

/// A handle's URL is set: when its host is PeerParty's, curl is told to take PeerParty's
/// key; when it was and isn't any more, the game's settings go back (tls.rs).
fn certificates(copy: &Copy, h: usize, url: &str) {
    let host = tls::https_host(url);
    let local = host.as_deref().is_some_and(answered_here);
    let plan = if local {
        let Some(pin) = hooks::curl_pin() else {
            return;
        };
        crate::sys::lock(&STATE.tls).url(h, true, Some(pin))
    } else {
        let mut tls = crate::sys::lock(&STATE.tls);
        if !tls.is_ours(h) {
            return;
        }
        tls.url(h, false, None)
    };
    let Some(hook) = copy.setopt.get() else {
        return;
    };
    for (i, (option, v)) in plan.iter().enumerate() {
        // SAFETY: `hook` is the real `curl_easy_setopt`, and `v` stays alive for the duration of the loop.
        let code = unsafe { hook.call(h, *option, v.arg(), 0) };
        if i == 0 && local && code != 0 {
            crate::sys::lock(&STATE.tls).unpinned(h);
            crate::log::throttled_key(("curl no pin", copy.label()), 1, |_| {
                log!(
                    "gap: curl {} can't pin a public key (CURLcode {code}): its certificate check is left as it is, and refuses PeerParty's",
                    copy.label()
                );
            });
            return;
        }
    }
    if local {
        let host = host.unwrap_or_default();
        crate::log::throttled_key(("curl pin", copy.label(), &host), 1, |_| {
            log!(
                "curl {}: {host} is answered here; that request accepts PeerParty's certificate only",
                copy.label()
            );
        });
    }
}

fn answered_here(host: &str) -> bool {
    #[cfg(test)]
    if crate::sys::lock(&tests::LOCAL_HOST).as_deref() == Some(host) {
        return true;
    }
    hooks::answered_here(host)
}

/// `curl_easy_reset`: every option back to curl's default, so nothing is wrapped or
/// pinned, and the handle's last call is over.
unsafe extern "C" fn reset<const I: usize>(h: usize) {
    crate::sys::ffi::catch_ffi((), || {
        let call = {
            let mut calls = crate::sys::lock(&STATE.calls);
            // Detach rather than zeroing in place: a handle cloned via `curl_easy_duphandle`
            // may still hold this leaked slot pointer and its original callback/data.
            calls.slots.remove(&h);
            calls.by_handle.remove(&h)
        };
        crate::sys::lock(&STATE.tls).forget(h);
        if let Some(copy) = STATE.copies.get(I) {
            if let Some(call) = call.filter(trace::Call::done) {
                finish(copy, copy.kind().unwrap_or(Kind::XCurl), call);
            }
            if let Some(hook) = copy.reset.get() {
                // SAFETY: `hook` is the real `curl_easy_reset` function for this library copy.
                unsafe { hook.call(h) }
            }
        }
    });
}

unsafe extern "C" fn cleanup<const I: usize>(h: usize) {
    crate::sys::ffi::catch_ffi((), || {
        if let Some(copy) = STATE.copies.get(I) {
            let kind = copy.kind().unwrap_or(Kind::XCurl);
            let call = {
                // The slot itself stays (never freed): a copy made of this handle may still
                // point at it. Only the handle's claim on it goes, since curl_easy_init can
                // hand the same address out again, and a new handle starts with nothing wrapped.
                let mut calls = crate::sys::lock(&STATE.calls);
                calls.slots.remove(&h);
                calls.by_handle.remove(&h)
            };
            crate::sys::lock(&STATE.tls).forget(h);
            if let Some(call) = call {
                finish(copy, kind, call);
            }
            if let Some(hook) = copy.cleanup.get() {
                // SAFETY: `hook` is the real `curl_easy_cleanup` function for this library copy.
                unsafe { hook.call(h) }
            }
        }
    });
}

#[cfg(test)]
mod tests;
