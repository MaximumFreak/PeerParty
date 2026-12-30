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
//! hold title data is kept (up to `harvest::MAX_BODY`, other calls' bodies not at all) and
//! handed to the harvest once the call is over: at `curl_easy_cleanup`, at
//! `curl_easy_reset`, or when the handle, used again, is given its next URL or method.
//! curl's status code isn't read; the harvest goes by the body's shape.

pub mod auto;
pub mod tls;

use peerparty_core::sync::traced;
use std::collections::{HashMap, VecDeque};
use std::ffi::CString;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{LazyLock, OnceLock};

use crate::config::hooks::{Function, ModuleHooks};
use crate::log;
use crate::sys::detour::{Armed, DetourSlot};
use crate::sys::pe::Export;
use crate::sys::scan::{self, Found};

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

const BODY_MAX: usize = 4096;
/// The most of an answer kept for the harvest: one byte over its bound, so a longer one is
/// seen as too long rather than cut.
const HARVEST_MAX: usize = crate::rallyhere::harvest::MAX_BODY + 1;
/// The longest URL read from the game.
const URL_MAX: usize = 8192;
/// Requests remembered at most, for a curl whose cleanup isn't hooked.
const KEEP: usize = 4096;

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
    what: OnceLock<(Kind, String)>,
    setopt: DetourSlot<SetOpt>,
    cleanup: DetourSlot<Cleanup>,
    reset: DetourSlot<Cleanup>,
}

impl Copy {
    const fn new() -> Copy {
        Copy {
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
}

/// The copies a process may have hooked at once; a game has one or two.
const COPIES_MAX: usize = 4;
/// The detours, one set per copy (each knows its copy by its index).
const SETOPTS: [SetOpt; COPIES_MAX] = [setopt::<0>, setopt::<1>, setopt::<2>, setopt::<3>];
const CLEANUPS: [Cleanup; COPIES_MAX] = [cleanup::<0>, cleanup::<1>, cleanup::<2>, cleanup::<3>];
const RESETS: [Cleanup; COPIES_MAX] = [reset::<0>, reset::<1>, reset::<2>, reset::<3>];

#[derive(Default)]
struct Call {
    url: String,
    /// The method the request options make: the last of `CURLOPT_POST`, `_POSTFIELDS`,
    /// `_COPYPOSTFIELDS`, `_UPLOAD`, `_NOBODY` set (`HTTPGET`, or the same one turned off,
    /// goes back to GET); empty for GET.
    base: &'static str,
    /// `CURLOPT_CUSTOMREQUEST`, which wins over `base`.
    custom: Option<&'static str>,
    sent: Vec<u8>,
    got: Vec<u8>,
    /// Its answer goes to the RallyHere harvest (`harvest::watches`).
    harvest: bool,
}

impl Call {
    fn method(&self) -> &'static str {
        self.custom.unwrap_or(if self.base.is_empty() {
            "GET"
        } else {
            self.base
        })
    }

    /// Whether the call went out: a body was sent or received.
    fn done(&self) -> bool {
        !self.sent.is_empty() || !self.got.is_empty()
    }

    /// A handle used again: once its call went out, the next option set is for the next
    /// call, which starts with the handle's options (its URL and method stay). The call
    /// that is over.
    fn next(&mut self) -> Option<Call> {
        if !self.done() {
            return None;
        }
        let next = Call {
            url: self.url.clone(),
            base: self.base,
            custom: self.custom,
            harvest: self.harvest,
            ..Call::default()
        };
        Some(std::mem::replace(self, next))
    }
}

/// A `CURLOPT_CUSTOMREQUEST` method, as the trace names it.
fn custom_method(value: usize) -> &'static str {
    match crate::sys::read::cstr(value)
        .unwrap_or_default()
        .to_ascii_uppercase()
        .as_str()
    {
        "GET" => "GET",
        "DELETE" => "DELETE",
        "PUT" => "PUT",
        "PATCH" => "PATCH",
        "POST" => "POST",
        "HEAD" => "HEAD",
        _ => "OTHER",
    }
}

/// One direction (read or write) of a handle's body callback: what the game set.
#[derive(Default, Clone, Copy)]
struct Side {
    func: usize,
    data: usize,
    data_set: bool,
}

impl Side {
    /// The game's callback is wrapped only once both it and its data pointer are known:
    /// the wrapper is passed a slot of ours as its data, and curl's own default callback
    /// (no function set) must never be handed that slot.
    fn wrapped(&self) -> bool {
        self.func != 0 && self.data_set
    }
}

/// What the wrappers get as their data pointer: one per handle address, never freed,
/// so a handle copied by `curl_easy_duphandle` (which copies our slot along) still
/// finds the callback the game set.
struct Slot {
    handle: usize,
    read: traced::Mutex<Side>,
    write: traced::Mutex<Side>,
}

#[derive(Default)]
struct Calls {
    by_handle: HashMap<usize, Call>,
    handle_order: VecDeque<usize>,
    slots: HashMap<usize, &'static Slot>,
}

impl Calls {
    fn entry_bounded(&mut self, handle: usize) -> &mut Call {
        use std::collections::hash_map::Entry;
        if self.by_handle.len() >= KEEP && !self.by_handle.contains_key(&handle) {
            while self.by_handle.len() >= KEEP {
                if let Some(old) = self.handle_order.pop_front() {
                    self.by_handle.remove(&old);
                } else {
                    break;
                }
            }
        }
        match self.by_handle.entry(handle) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                self.handle_order.push_back(handle);
                entry.insert(Call::default())
            }
        }
    }
}

fn new_calls() -> traced::Mutex<Calls> {
    traced::Mutex::new("curl.calls", Default::default())
}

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
    used: AtomicUsize,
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
            used: AtomicUsize::new(0),
            hooked: traced::Mutex::new("curl.hooked", Vec::new()),
            calls: LazyLock::new(new_calls),
            tls: LazyLock::new(new_tls),
        }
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
    STATE
        .copies
        .iter()
        .any(|c| c.kind() == Some(Kind::XCurl) && c.setopt.is_armed())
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
    let Ok(i) = STATE
        .used
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |u| {
            (u < COPIES_MAX).then_some(u + 1)
        })
    else {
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
    let _ = copy.what.set((kind, module.to_string()));
    let arm = |slot: &DetourSlot<Cleanup>, at: usize, detour: Cleanup, label: &str| {
        slot.try_arm_at(at, detour, "curl", label, late) == Armed::Hooked
    };
    // Cleanup and reset first: by the time setopt notes a handle, its end is seen too.
    if !arm(&copy.cleanup, cleanup, cleanup_d, "curl_easy_cleanup") {
        release_hooked();
        let _ = STATE
            .used
            .compare_exchange(i + 1, i, Ordering::Relaxed, Ordering::Relaxed);
        log!("curl {module}: curl_easy_cleanup couldn't be hooked; curl_easy_setopt left alone");
        return 0;
    }
    let reset_armed = arm(&copy.reset, reset, reset_d, "curl_easy_reset");
    let setopt_armed = copy
        .setopt
        .try_arm_at(setopt, setopt_d, "curl", "curl_easy_setopt", late)
        == Armed::Hooked;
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
        // Only reclaim the slot if `cleanup` never populated its write-once `OnceLock`.
        if !copy.cleanup.is_armed() {
            let _ = STATE
                .used
                .compare_exchange(i + 1, i, Ordering::Relaxed, Ordering::Relaxed);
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

/// The host and path of an `https://host/path?query` URL.
pub(crate) fn split_url(url: &str) -> (&str, &str) {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    match rest.find(['/', '?', '#']) {
        Some(i) if rest.as_bytes().get(i) == Some(&b'/') => (&rest[..i], &rest[i..]),
        Some(i) => (&rest[..i], "/"),
        None => (rest, "/"),
    }
}

fn host_of(url: &str) -> String {
    split_url(url)
        .0
        .rsplit('@')
        .next()
        .unwrap_or_default()
        .split(':')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
}

#[cfg(test)]
pub(super) fn is_xbox(url: &str) -> bool {
    host_of(url).ends_with(".xboxlive.com")
}

/// Whether a request to `url` is logged by the trace.
fn traced(kind: Kind, url: &str) -> bool {
    let host = host_of(url);
    host.ends_with(".xboxlive.com")
        || (kind != Kind::XCurl && crate::net::dns::is_service_host(&host))
}

fn new_slot(h: usize) -> &'static Slot {
    Box::leak(Box::new(Slot {
        handle: h,
        read: traced::Mutex::new("curl.slot.read", Side::default()),
        write: traced::Mutex::new("curl.slot.write", Side::default()),
    }))
}

/// A body option set on a handle (`func`: its callback, else its data pointer): what
/// curl is given instead, and the other option of the pair to set too when this one
/// starts or ends the wrapping (`after`: whether the paired option must be set after
/// this option so curl never transiently holds `(wrapper, game_data)`).
fn body_option(
    slot: &'static Slot,
    write: bool,
    func: bool,
    value: usize,
) -> (usize, Option<(u32, usize, bool)>) {
    let (side, wrapper, func_opt, data_opt) = if write {
        (
            &slot.write,
            write_wrap as DataFn as usize,
            OPT_WRITEFUNCTION,
            OPT_WRITEDATA,
        )
    } else {
        (
            &slot.read,
            read_wrap as DataFn as usize,
            OPT_READFUNCTION,
            OPT_READDATA,
        )
    };
    let mut s = crate::sys::lock(side);
    let was = s.wrapped();
    if func {
        s.func = value;
    } else {
        s.data = value;
        s.data_set = true;
    }
    let now = s.wrapped();
    let ours = slot as *const Slot as usize;
    let value = match (now, func) {
        (true, true) => wrapper,
        (true, false) => ours,
        (false, _) => value,
    };
    let other = match (was, now, func) {
        // Set our data pointer before installing our wrapper callback.
        (false, true, true) => Some((data_opt, ours, false)),
        // This call sets our data pointer; install our wrapper callback after it.
        (false, true, false) => Some((func_opt, wrapper, true)),
        // Clear our wrapper callback first, then restore the game's data pointer.
        (true, false, true) => Some((data_opt, s.data, true)),
        _ => None,
    };
    (value, other)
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
        crate::https::learn::inspect_url(u);
    }
    let body_opt = matches!(
        option,
        OPT_READFUNCTION | OPT_WRITEFUNCTION | OPT_READDATA | OPT_WRITEDATA
    );
    let harvesting = (url.is_some() || body_opt) && crate::rallyhere::harvest::active();
    let watched = harvesting
        && url
            .as_deref()
            .is_some_and(|u| crate::rallyhere::harvest::watches(&host_of(u), split_url(u).1));
    if kind != Kind::XCurl {
        if let Some(url) = &url {
            certificates(copy, h, url);
        } else if option == OPT_URL {
            certificates(copy, h, "");
        } else if tls::is_option(option) {
            let text = (option == tls::OPT_PINNEDPUBLICKEY && value != 0)
                .then(|| crate::sys::read::utf8(value, URL_MAX).and_then(|t| CString::new(t).ok()))
                .flatten();
            if let Some(v) = crate::sys::lock(&STATE.tls).set(
                h,
                option,
                value,
                text,
                crate::https::tls::curl_pin,
            ) {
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
                let slot: &'static Slot = c.slots.entry(h).or_insert_with(|| new_slot(h));
                let write = matches!(option, OPT_WRITEFUNCTION | OPT_WRITEDATA);
                let func = matches!(option, OPT_READFUNCTION | OPT_WRITEFUNCTION);
                (value, also) = body_option(slot, write, func, value);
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
        let Some(pin) = crate::https::tls::curl_pin() else {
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
    crate::net::dns::answered_here(host)
}

/// The handle, and the game's callback and data, behind a wrapper's data pointer:
/// always one of our slots (the wrapper is only ever set together with one), which are
/// never freed.
fn original(data: usize, write: bool) -> Option<(usize, DataFn, usize)> {
    if data == 0 {
        return None;
    }
    // SAFETY: `data` is always a leaked `&'static Slot` installed alongside our wrapper callback.
    let slot = unsafe { &*(data as *const Slot) };
    let s = *crate::sys::lock(if write { &slot.write } else { &slot.read });
    (s.func != 0).then(|| {
        (
            slot.handle,
            // SAFETY: `s.func` is the non-null `DataFn` callback registered by the game for this handle.
            unsafe { std::mem::transmute::<usize, DataFn>(s.func) },
            s.data,
        )
    })
}

fn keep(h: usize, bytes: &[u8], write: bool) {
    let mut calls = crate::sys::lock(&STATE.calls);
    if let Some(call) = calls.by_handle.get_mut(&h) {
        // The harvest takes answers only; without the trace nothing else is kept.
        let max = if call.harvest && write {
            HARVEST_MAX
        } else if trace() {
            BODY_MAX
        } else {
            0
        };
        let buf = if write { &mut call.got } else { &mut call.sent };
        let room = max.saturating_sub(buf.len());
        buf.extend_from_slice(bytes.get(..bytes.len().min(room)).unwrap_or(bytes));
    }
}

/// CURL_READFUNC_ABORT.
const READ_ABORT: usize = 0x1000_0000;

/// Computes `size * n` for libcurl read/write callbacks, returning `None` if it
/// overflows `usize` or exceeds `isize::MAX` (required by `slice::from_raw_parts`).
fn checked_slice_len(size: usize, n: usize) -> Option<usize> {
    size.checked_mul(n)
        .filter(|&len| len <= isize::MAX as usize)
}

unsafe extern "C" fn read_wrap(buf: *mut u8, size: usize, n: usize, data: usize) -> usize {
    crate::sys::ffi::catch_ffi(READ_ABORT, || {
        let Some((h, f, game_data)) = original(data, false) else {
            return READ_ABORT;
        };
        // SAFETY: `f` is the game's original `CURLOPT_READFUNCTION` callback and receives the caller-supplied buffer, size, count, and `game_data`.
        let got = unsafe { f(buf, size, n, game_data) };
        // CURL_READFUNC_ABORT / PAUSE are large sentinels, not lengths.
        if !buf.is_null()
            && let Some(cap) = checked_slice_len(size, n)
            && got <= cap
        {
            // SAFETY: `buf` is non-null, `f` reported writing `got` bytes within `size * n`, and `checked_slice_len` verified `got <= isize::MAX`.
            keep(h, unsafe { std::slice::from_raw_parts(buf, got) }, false);
        }
        got
    })
}

unsafe extern "C" fn write_wrap(buf: *mut u8, size: usize, n: usize, data: usize) -> usize {
    crate::sys::ffi::catch_ffi(0, || {
        let Some((h, f, game_data)) = original(data, true) else {
            return 0;
        };
        if !buf.is_null()
            && let Some(len) = checked_slice_len(size, n)
        {
            // SAFETY: `buf` is non-null and libcurl guarantees `size * n` readable bytes; `checked_slice_len` verified no overflow and `len <= isize::MAX`.
            keep(h, unsafe { std::slice::from_raw_parts(buf, len) }, true);
        }
        // SAFETY: `f` is the game's original `CURLOPT_WRITEFUNCTION` callback and receives the caller-supplied buffer, size, count, and `game_data`.
        unsafe { f(buf, size, n, game_data) }
    })
}

/// `curl_easy_reset`: every option back to curl's default, so nothing is wrapped or
/// pinned, and the handle's last call is over.
unsafe extern "C" fn reset<const I: usize>(h: usize) {
    crate::sys::ffi::catch_ffi((), || {
        let call = {
            let mut calls = crate::sys::lock(&STATE.calls);
            calls.slots.remove(&h);
            calls.by_handle.remove(&h)
        };
        crate::sys::lock(&STATE.tls).forget(h);
        if let Some(copy) = STATE.copies.get(I) {
            if let Some(call) = call.filter(Call::done) {
                finish(copy, copy.kind().unwrap_or(Kind::XCurl), call);
            }
            if let Some(hook) = copy.reset.get() {
                // SAFETY: `hook` is the real `curl_easy_reset` function for this library copy.
                unsafe { hook.call(h) }
            }
        }
    });
}

fn text(bytes: &[u8]) -> String {
    let mut s = String::from_utf8_lossy(bytes.get(..bytes.len().min(BODY_MAX)).unwrap_or(bytes))
        .replace(['\r', '\n'], " ");
    if bytes.len() >= BODY_MAX {
        s.push_str("...");
    }
    s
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

/// A call that is over: logged when traced, its answer handed to the harvest when held for it.
fn finish(copy: &Copy, kind: Kind, call: Call) {
    let (host, path) = split_url(&call.url);
    let method = call.method();
    if traced(kind, &call.url) {
        if let Some(x) = crate::xboxlive::own_xuid_in(host, path) {
            crate::xboxlive::learn(x);
        }
        if trace() {
            log!(
                "http-trace {} {} {} sent {} got {}",
                copy.label(),
                method,
                call.url,
                text(&call.sent),
                text(&call.got)
            );
        } else {
            let host = host_of(&call.url);
            let shape = crate::xboxlive::shape(path);
            crate::log::throttled_key(("curl", copy.label(), method, &host, &shape), 2, |n| {
                log!(
                    "curl {} {} https://{host}{shape} n={n}",
                    copy.label(),
                    method
                );
            });
        }
    }
    if call.harvest {
        crate::rallyhere::harvest::observed(method, path, &call.got);
    }
}

#[cfg(test)]
mod tests;
