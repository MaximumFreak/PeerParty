//! Per-handle libcurl body wrapping, HTTP trace logging, and RallyHere harvest forwarding.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};

use peerparty_core::sync::traced;

use super::{
    Copy, DataFn, Kind, OPT_READDATA, OPT_READFUNCTION, OPT_WRITEDATA, OPT_WRITEFUNCTION, STATE,
    hooks, trace,
};
use crate::log;

const BODY_MAX: usize = 4096;
/// Requests remembered at most, for a curl whose cleanup isn't hooked.
pub(super) const KEEP: usize = 4096;

/// CURL_READFUNC_ABORT.
const READ_ABORT: usize = 0x1000_0000;

#[derive(Default)]
pub(super) struct Call {
    pub url: String,
    /// The method the request options make: the last of `CURLOPT_POST`, `_POSTFIELDS`,
    /// `_COPYPOSTFIELDS`, `_UPLOAD`, `_NOBODY` set (`HTTPGET`, or the same one turned off,
    /// goes back to GET); empty for GET.
    pub base: &'static str,
    /// `CURLOPT_CUSTOMREQUEST`, which wins over `base`.
    pub custom: Option<&'static str>,
    pub sent: Vec<u8>,
    pub got: Vec<u8>,
    /// Its answer goes to the RallyHere harvest (`harvest::watches`).
    pub harvest: bool,
}

impl Call {
    pub(super) fn method(&self) -> &'static str {
        self.custom.unwrap_or(if self.base.is_empty() {
            "GET"
        } else {
            self.base
        })
    }

    /// Whether the call went out: a body was sent or received.
    pub(super) fn done(&self) -> bool {
        !self.sent.is_empty() || !self.got.is_empty()
    }

    /// A handle used again: once its call went out, the next option set is for the next
    /// call, which starts with the handle's options (its URL and method stay). The call
    /// that is over.
    pub(super) fn next(&mut self) -> Option<Call> {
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
pub(super) fn custom_method(value: usize) -> &'static str {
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
pub(super) struct Side {
    pub func: usize,
    pub data: usize,
    pub data_set: bool,
}

impl Side {
    /// The game's callback is wrapped only once both it and its data pointer are known:
    /// the wrapper is passed a slot of ours as its data, and curl's own default callback
    /// (no function set) must never be handed that slot.
    pub(super) fn wrapped(&self) -> bool {
        self.func != 0 && self.data_set
    }
}

/// What the wrappers get as their data pointer: one per handle address, never freed,
/// so a handle copied by `curl_easy_duphandle` (which copies our slot along) still
/// finds the callback the game set.
pub(super) struct Slot {
    pub handle: usize,
    pub read: traced::Mutex<Side>,
    pub write: traced::Mutex<Side>,
}

#[derive(Default)]
pub(super) struct Calls {
    pub by_handle: HashMap<usize, Call>,
    pub handle_order: VecDeque<usize>,
    pub slots: HashMap<usize, &'static Slot>,
}

impl Calls {
    pub(super) fn entry_bounded(&mut self, handle: usize) -> &mut Call {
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

pub(super) fn new_calls() -> traced::Mutex<Calls> {
    traced::Mutex::new("curl.calls", Default::default())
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

pub(super) fn host_of(url: &str) -> String {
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

/// Whether a request to `url` is logged by the trace.
pub(super) fn traced(kind: Kind, url: &str) -> bool {
    let host = host_of(url);
    host.ends_with(".xboxlive.com") || (kind != Kind::XCurl && hooks::is_service_host(&host))
}

/// Maximum number of leaked callback slots allocated for the process lifetime.
pub(super) const MAX_LEAKED_SLOTS: usize = 4096;
static LEAKED_SLOTS: AtomicUsize = AtomicUsize::new(0);

pub(super) fn try_reserve_slot(counter: &AtomicUsize, cap: usize) -> bool {
    counter
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
            (n < cap).then_some(n + 1)
        })
        .is_ok()
}

pub(super) fn new_slot(h: usize) -> Option<&'static Slot> {
    if !try_reserve_slot(&LEAKED_SLOTS, MAX_LEAKED_SLOTS) {
        crate::log::throttled_key(("curl", "slots-cap"), 1, |n| {
            log!("curl slot table full ({MAX_LEAKED_SLOTS}), refusing new callback slot n={n}");
        });
        return None;
    }
    Some(Box::leak(Box::new(Slot {
        handle: h,
        read: traced::Mutex::new("curl.slot.read", Side::default()),
        write: traced::Mutex::new("curl.slot.write", Side::default()),
    })))
}

/// A body option set on a handle (`func`: its callback, else its data pointer): what
/// curl is given instead, and the other option of the pair to set too when this one
/// starts or ends the wrapping (`after`: whether the paired option must be set after
/// this option so curl never transiently holds `(wrapper, game_data)`).
pub(super) fn body_option(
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

/// The handle, and the game's callback and data, behind a wrapper's data pointer:
/// always one of our slots (the wrapper is only ever set together with one), which are
/// never freed.
pub(super) fn original(data: usize, write: bool) -> Option<(usize, DataFn, usize)> {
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
            hooks::harvest_max_body()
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

/// Computes `size * n` for libcurl read/write callbacks, returning `None` if it
/// overflows `usize` or exceeds `isize::MAX` (required by `slice::from_raw_parts`).
pub(super) fn checked_slice_len(size: usize, n: usize) -> Option<usize> {
    size.checked_mul(n)
        .filter(|&len| len <= isize::MAX as usize)
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn read_wrap(
        buf: *mut u8,
        size: usize,
        n: usize,
        data: usize,
    ) -> usize = READ_ABORT; {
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
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "C" fn write_wrap(
        buf: *mut u8,
        size: usize,
        n: usize,
        data: usize,
    ) -> usize {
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
    }
}

fn text(bytes: &[u8]) -> String {
    let mut s = String::from_utf8_lossy(bytes.get(..bytes.len().min(BODY_MAX)).unwrap_or(bytes))
        .replace(['\r', '\n'], " ");
    if bytes.len() >= BODY_MAX {
        s.push_str("...");
    }
    s
}

/// A call that is over: logged when traced, its answer handed to the harvest when held for it.
pub(super) fn finish(copy: &Copy, kind: Kind, call: Call) {
    let (host, path) = split_url(&call.url);
    let method = call.method();
    if traced(kind, &call.url) {
        hooks::xbox_learn_from(host, path);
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
            let shape = hooks::xbox_shape(path);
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
        hooks::harvest_observed(method, path, &call.got);
    }
}
