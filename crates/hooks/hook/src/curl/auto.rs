//! Automatic discovery of statically-linked libcurl / OpenSSL TLS hooks in x64 PE modules.
//!
//! Many games statically link libcurl with OpenSSL and configure a custom
//! `CURLOPT_SSL_CTX_FUNCTION` (e.g., custom CA pinning via `SSL_CTX_set_verify`),
//! bypassing both CryptoAPI (`ROOT`) and `SSL_CERT_FILE`. Even in packed/obfuscated
//! binaries where `Curl_vsetopt` is virtualized, libcurl's `ossl_connect_step1` and
//! `ossl_connect_step2` (`lib/vtls/openssl.c`) call five OpenSSL functions right around
//! well-known diagnostic strings:
//! - `SSL_CTX_load_verify_locations` before `"error setting certificate verify locations:"`
//! - `SSL_CTX_set_verify` before `"error signaled by ssl ctx callback"`
//! - `SSL_new` before `"SSL: couldn't create a context (handle)!"`
//! - `SSL_ctrl` before `"WARNING: failed to configure server name indication (SNI) TLS extension\n"`
//! - `SSL_connect` at the top of `ossl_connect_step2` (found via `"SSL certificate problem: %s"`)
//!
//! For SNI hosts answered locally by PeerParty (`net::dns::answered_here`), PeerParty:
//! 1. Loads its per-process session Root CA into `SSL_CTX` via `SSL_CTX_load_verify_locations`.
//! 2. Wraps any custom `SSL_CTX_set_verify` callback so that during `SSL_connect` for a
//!    PeerParty-answered host, OpenSSL's real `preverify_ok` result (verified against
//!    PeerParty's session Root CA + SAN) is returned without running the game's CA pin.
//!
//! External hosts normally get their own `SSL_CTX` (`libcurl` creates a fresh one per connection) with the original `SSL_CTX_set_verify` callback untouched. A caller reusing one `SSL_CTX` across PeerParty and external hosts will inherit the loaded CA on that context.

use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::c_char;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{LazyLock, OnceLock};

use peerparty_core::sync::traced;

use crate::log;
use crate::sys::detour::{Armed, DetourSlot};
use crate::sys::pe;

/// Auto-discovers statically-linked libcurl/OpenSSL in a non-system module with `ossl_connect_step1` diagnostic strings, retrying in the background for `RETRY_FOR` on packed binaries.
pub fn attach(base: usize, module: &str, full_path: &str) {
    let lower = full_path.to_ascii_lowercase();
    if lower.contains("\\windows\\") || lower.contains("peerparty_hook") {
        return;
    }
    if !has_static_ossl_curl(base) {
        return;
    }
    if install_ossl(base, module, false) {
        return;
    }
    log!(
        "curl {module}: static libcurl/OpenSSL detected; waiting up to {}s for code to unpack",
        super::RETRY_FOR.as_secs()
    );
    let name = module.to_string();
    let started = std::thread::Builder::new()
        .name("peerparty-curl-auto".into())
        .spawn(move || {
            let module = name;
            let until = std::time::Instant::now() + super::RETRY_FOR;
            while std::time::Instant::now() < until {
                std::thread::sleep(super::RETRY_EVERY);
                if crate::sys::win::module_of(base) != base {
                    return;
                }
                if install_ossl(base, &module, true) {
                    return;
                }
            }
            log!("curl {module}: static libcurl/OpenSSL auto-discovery timed out");
        });
    if let Err(e) = started {
        log!("curl {module}: no thread for static libcurl/OpenSSL auto-discovery: {e}");
    }
}

/// OpenSSL `SSL_CTRL_SET_TLSEXT_HOSTNAME` (`ssl.h`, stable across OpenSSL 0.9.8..3.x).
const SSL_CTRL_SET_TLSEXT_HOSTNAME: i32 = 55;
/// OpenSSL `TLSEXT_NAMETYPE_host_name`.
const TLSEXT_NAMETYPE_HOST_NAME: isize = 0;

/// Anchor string inside `ossl_connect_step1` immediately after `SSL_ctrl` (SNI).
const SNI_WARN_ANCHOR: &[u8] =
    b"WARNING: failed to configure server name indication (SNI) TLS extension\n\0";
/// Anchor string inside `ossl_connect_step1` immediately after `SSL_new`.
#[cfg(target_arch = "x86_64")]
const SSL_NEW_ERR_ANCHOR: &[u8] = b"SSL: couldn't create a context (handle)!\0";
/// Anchor string prefix inside `ossl_connect_step1` immediately after `SSL_CTX_load_verify_locations`.
#[cfg(target_arch = "x86_64")]
const VERIFY_LOC_ERR_ANCHOR: &[u8] = b"error setting certificate verify locations:";
/// Anchor string inside `ossl_connect_step1` right after `SSL_CTX_set_verify` + `fsslctx`.
#[cfg(target_arch = "x86_64")]
const FSSLCTX_ERR_ANCHOR: &[u8] = b"error signaled by ssl ctx callback\0";
/// Anchor string inside `ossl_connect_step2` (contains `SSL_connect`).
#[cfg(target_arch = "x86_64")]
const CERT_PROBLEM_ANCHOR: &[u8] = b"SSL certificate problem: %s\0";

/// Maximum size of a single data section scanned for anchor strings.
const MAX_DATA_SECTION_SCAN: usize = 64 * 1024 * 1024;
/// Maximum tracked `ssl`/`ctx` entries retained in memory at once.
const MAX_TRACKED: usize = 1024;
/// Maximum number of statically-linked OpenSSL modules hooked per process.
const OSSL_MAX: usize = 4;

type SslNewFn = unsafe extern "C" fn(usize) -> usize;
type SslCtrlFn = unsafe extern "C" fn(usize, i32, isize, usize) -> isize;
type LoadVerifyLocationsFn = unsafe extern "C" fn(usize, *const c_char, *const c_char) -> i32;
type SetVerifyFn = unsafe extern "C" fn(usize, i32, usize);
type SslConnectFn = unsafe extern "C" fn(usize) -> i32;
type VerifyCbFn = unsafe extern "C" fn(i32, usize) -> i32;

/// Number of `usize` words scanned at the start of `SSL_CTX` to detect an
/// `app_verify_callback` installed by `CURLOPT_SSL_CTX_FUNCTION` (`SSL_CTX_set_cert_verify_callback`).
const CTX_SCAN_WORDS: usize = 64;

thread_local! {
    /// Active `SSL_connect` context on this thread: `(is_peerparty_host, game_verify_cb)`.
    static CONNECT_CTX: Cell<(bool, usize)> = const { Cell::new((false, 0)) };
}

struct ConnectGuard {
    prev: (bool, usize),
    /// `slot_addr` whose `app_verify_callback` was refcount-cleared for a PeerParty host.
    cleared_app_verify: Option<usize>,
    /// `slot_addr` held in shared mode for an external `SSL_connect` on a tracked `SSL_CTX`.
    held_ext_app_verify: Option<usize>,
}

impl ConnectGuard {
    #[cfg(test)]
    fn enter(is_peerparty: bool, game_cb: usize, app_verify_slot: Option<(usize, usize)>) -> Self {
        Self::enter_with_ext(is_peerparty, game_cb, app_verify_slot, None)
    }

    fn enter_with_ext(
        is_peerparty: bool,
        game_cb: usize,
        app_verify_slot: Option<(usize, usize)>,
        ext_app_verify_slot: Option<usize>,
    ) -> Self {
        let prev = CONNECT_CTX.replace((is_peerparty, game_cb));
        let mut cleared_app_verify = None;
        let mut held_ext_app_verify = None;
        if is_peerparty {
            if let Some((slot_addr, expected_cb)) = app_verify_slot
                && expected_cb != 0
                && slot_addr.is_multiple_of(std::mem::align_of::<usize>())
                && crate::sys::read::readable(slot_addr, std::mem::size_of::<usize>())
                && crate::sys::win::writable(slot_addr, std::mem::size_of::<usize>())
            {
                let (lock, cv) = &*OSSL.app_verify_sync;
                let mut map = lock.lock();
                while map.get(&slot_addr).is_some_and(|e| e.2 > 0) {
                    map = map.wait(cv);
                }
                if let Some((_, pp, _)) = map.get_mut(&slot_addr) {
                    *pp += 1;
                    cleared_app_verify = Some(slot_addr);
                } else {
                    // SAFETY: `slot_addr` is aligned and verified readable and writable for
                    // `size_of::<usize>()` bytes, and points to an `SSL_CTX` callback pointer slot.
                    let slot = unsafe { AtomicUsize::from_ptr(slot_addr as *mut usize) };
                    let cur = slot.load(Ordering::Acquire);
                    if cur == expected_cb {
                        slot.store(0, Ordering::Release);
                        map.insert(slot_addr, (cur, 1, 0));
                        cleared_app_verify = Some(slot_addr);
                    }
                }
            }
        } else if let Some(slot_addr) = ext_app_verify_slot {
            let (lock, cv) = &*OSSL.app_verify_sync;
            let mut map = lock.lock();
            while map.get(&slot_addr).is_some_and(|e| e.1 > 0) {
                map = map.wait(cv);
            }
            let entry = map.entry(slot_addr).or_insert((0, 0, 0));
            entry.2 += 1;
            held_ext_app_verify = Some(slot_addr);
        }
        Self {
            prev,
            cleared_app_verify,
            held_ext_app_verify,
        }
    }
}

impl Drop for ConnectGuard {
    fn drop(&mut self) {
        if let Some(slot_addr) = self.cleared_app_verify {
            let (lock, cv) = &*OSSL.app_verify_sync;
            let mut map = lock.lock();
            let mut notify = false;
            if let Some((saved_cb, pp, ext)) = map.get_mut(&slot_addr) {
                *pp = pp.saturating_sub(1);
                if *pp == 0 {
                    let saved = *saved_cb;
                    if saved != 0
                        && crate::sys::read::readable(slot_addr, std::mem::size_of::<usize>())
                        && crate::sys::win::writable(slot_addr, std::mem::size_of::<usize>())
                    {
                        // Restore while holding `map` using CAS from 0 so we never overwrite
                        // memory if the SSL_CTX was freed and reused by another object while
                        // `SSL_connect` was running.
                        // SAFETY: `slot_addr` was validated as aligned, readable, and writable;
                        // CAS(0 -> saved) only writes if the slot still holds our cleared zero.
                        let slot = unsafe { AtomicUsize::from_ptr(slot_addr as *mut usize) };
                        let _ =
                            slot.compare_exchange(0, saved, Ordering::AcqRel, Ordering::Acquire);
                    }
                    if *ext == 0 {
                        map.remove(&slot_addr);
                    } else {
                        *saved_cb = 0;
                    }
                    notify = true;
                }
            }
            drop(map);
            if notify {
                cv.notify_all();
            }
        }
        if let Some(slot_addr) = self.held_ext_app_verify {
            let (lock, cv) = &*OSSL.app_verify_sync;
            let mut map = lock.lock();
            let mut notify = false;
            if let Some((_, pp, ext)) = map.get_mut(&slot_addr) {
                *ext = ext.saturating_sub(1);
                if *ext == 0 {
                    if *pp == 0 {
                        map.remove(&slot_addr);
                    }
                    notify = true;
                }
            }
            drop(map);
            if notify {
                cv.notify_all();
            }
        }
        CONNECT_CTX.set(self.prev);
    }
}

#[derive(Default)]
struct Tracked {
    ssl_to_ctx: HashMap<usize, usize>,
    ssl_to_ctx_order: VecDeque<usize>,
    ctx_verify_cb: HashMap<usize, usize>,
    /// Bitmask of zero `usize` words in `ctx[0..CTX_SCAN_WORDS]` recorded when libcurl
    /// calls `SSL_CTX_set_verify(ctx, mode, NULL)` before `CURLOPT_SSL_CTX_FUNCTION`.
    ctx_zero_mask: HashMap<usize, u64>,
    ctx_zero_mask_order: VecDeque<usize>,
    /// `(slot_addr, callback_addr)` for an `app_verify_callback` installed inside
    /// `CURLOPT_SSL_CTX_FUNCTION` (via `SSL_CTX_set_cert_verify_callback`).
    ssl_app_verify: HashMap<usize, (usize, usize)>,
    ssl_app_verify_order: VecDeque<usize>,
    /// `ctx -> (slot_addr, callback_addr)` for any `SSL_CTX` whose `app_verify_callback` slot was observed.
    ctx_app_verify: HashMap<usize, (usize, usize)>,
    ctx_app_verify_order: VecDeque<usize>,
    /// `SSL_CTX` pointers that already had PeerParty's session Root CA loaded (bounded).
    ctx_ca_loaded: HashMap<usize, ()>,
    ctx_ca_loaded_order: VecDeque<usize>,
    ssl_verify_cb: HashMap<usize, usize>,
    peerparty_ssls: HashSet<usize>,
    peerparty_ssls_order: VecDeque<usize>,
}

impl Tracked {
    fn insert_peerparty_ssl(&mut self, ssl: usize) {
        if self.peerparty_ssls.contains(&ssl) {
            return;
        }
        while self.peerparty_ssls.len() >= MAX_TRACKED {
            if let Some(old) = self.peerparty_ssls_order.pop_front() {
                self.peerparty_ssls.remove(&old);
            } else {
                break;
            }
        }
        self.peerparty_ssls_order.push_back(ssl);
        self.peerparty_ssls.insert(ssl);
    }
}

fn track_fifo<V>(map: &mut HashMap<usize, V>, order: &mut VecDeque<usize>, key: usize, val: V) {
    crate::util::baas::bounded_fifo_insert(map, order, key, val, MAX_TRACKED, true);
}

struct OsslCopy {
    module: OnceLock<String>,
    code_ranges: OnceLock<Vec<(usize, usize)>>,
    ssl_new: DetourSlot<SslNewFn>,
    ssl_ctrl: DetourSlot<SslCtrlFn>,
    set_verify: DetourSlot<SetVerifyFn>,
    ssl_connect: DetourSlot<SslConnectFn>,
    load_verify_locations: AtomicUsize,
}

impl OsslCopy {
    const fn new() -> Self {
        Self {
            module: OnceLock::new(),
            code_ranges: OnceLock::new(),
            ssl_new: DetourSlot::new(),
            ssl_ctrl: DetourSlot::new(),
            set_verify: DetourSlot::new(),
            ssl_connect: DetourSlot::new(),
            load_verify_locations: AtomicUsize::new(0),
        }
    }

    fn label(&self) -> &str {
        self.module.get().map_or("openssl", String::as_str)
    }
}

type AppVerifySync = (
    traced::Mutex<HashMap<usize, (usize, usize, usize)>>,
    peerparty_core::sync::Condvar,
);

struct OsslState {
    copies: [OsslCopy; OSSL_MAX],
    used: AtomicUsize,
    hooked_bases: traced::Mutex<Vec<usize>>,
    tracked: LazyLock<traced::Mutex<Tracked>>,
    /// Per-`slot_addr` coordination `(saved_cb, pp_count, ext_count)` so clearing
    /// `SSL_CTX::app_verify_callback` for PeerParty hosts never strips pinning from
    /// concurrent external `SSL_connect` calls sharing the same `SSL_CTX`.
    app_verify_sync: LazyLock<AppVerifySync>,
}

impl OsslState {
    const fn new() -> Self {
        Self {
            copies: [const { OsslCopy::new() }; OSSL_MAX],
            used: AtomicUsize::new(0),
            hooked_bases: traced::Mutex::new("curl.auto.bases", Vec::new()),
            tracked: LazyLock::new(|| traced::Mutex::new("curl.auto.tracked", Tracked::default())),
            app_verify_sync: LazyLock::new(|| {
                (
                    traced::Mutex::new("curl.auto.app_verify_sync", HashMap::new()),
                    peerparty_core::sync::Condvar::new(),
                )
            }),
        }
    }
}

static OSSL: OsslState = OsslState::new();

macro_rules! ossl_slot_detours {
    ($($idx:literal => $new_fn:ident, $ctrl_fn:ident, $sv_fn:ident, $conn_fn:ident);* $(;)?) => {
        $(
            crate::sys::ffi::ffi_fn! {
                unsafe extern "C" fn $new_fn(ctx: usize) -> usize {
                    handle_ssl_new($idx, ctx)
                }
            }
            crate::sys::ffi::ffi_fn! {
                unsafe extern "C" fn $ctrl_fn(ssl: usize, cmd: i32, larg: isize, parg: usize) -> isize {
                    handle_ssl_ctrl($idx, ssl, cmd, larg, parg)
                }
            }
            crate::sys::ffi::ffi_fn! {
                unsafe extern "C" fn $sv_fn(ctx: usize, mode: i32, cb: usize) {
                    handle_set_verify($idx, ctx, mode, cb);
                }
            }
            crate::sys::ffi::ffi_fn! {
                unsafe extern "C" fn $conn_fn(ssl: usize) -> i32 = -1; {
                    handle_ssl_connect($idx, ssl)
                }
            }
        )*

        const SSL_NEW_DETOURS: [SslNewFn; OSSL_MAX] = [$($new_fn),*];
        const SSL_CTRL_DETOURS: [SslCtrlFn; OSSL_MAX] = [$($ctrl_fn),*];
        const SET_VERIFY_DETOURS: [SetVerifyFn; OSSL_MAX] = [$($sv_fn),*];
        const SSL_CONNECT_DETOURS: [SslConnectFn; OSSL_MAX] = [$($conn_fn),*];
    };
}

ossl_slot_detours! {
    0 => detour_ssl_new_0, detour_ssl_ctrl_0, detour_set_verify_0, detour_ssl_connect_0;
    1 => detour_ssl_new_1, detour_ssl_ctrl_1, detour_set_verify_1, detour_ssl_connect_1;
    2 => detour_ssl_new_2, detour_ssl_ctrl_2, detour_set_verify_2, detour_ssl_connect_2;
    3 => detour_ssl_new_3, detour_ssl_ctrl_3, detour_set_verify_3, detour_ssl_connect_3;
}

fn zero_word_mask(ctx: usize) -> Option<u64> {
    let bytes = CTX_SCAN_WORDS * std::mem::size_of::<usize>();
    if ctx == 0 || !crate::sys::read::readable(ctx, bytes) {
        return None;
    }
    // SAFETY: `ctx` is non-zero and verified readable for `CTX_SCAN_WORDS` words.
    let words = unsafe { std::slice::from_raw_parts(ctx as *const usize, CTX_SCAN_WORDS) };
    let mut mask = 0u64;
    for (i, &w) in words.iter().enumerate() {
        if w == 0 {
            mask |= 1u64 << i;
        }
    }
    Some(mask)
}

fn find_new_ctx_code_cb(
    ctx: usize,
    zero_mask: u64,
    code_ranges: &[(usize, usize)],
) -> Option<(usize, usize)> {
    let word_size = std::mem::size_of::<usize>();
    let bytes = CTX_SCAN_WORDS * word_size;
    if ctx == 0 || zero_mask == 0 || !crate::sys::read::readable(ctx, bytes) {
        return None;
    }
    // SAFETY: `ctx` is non-zero and verified readable for `CTX_SCAN_WORDS` words.
    let words = unsafe { std::slice::from_raw_parts(ctx as *const usize, CTX_SCAN_WORDS) };
    let our_cb = detour_verify_cb as *const () as usize;
    for (i, &w) in words.iter().enumerate() {
        if (zero_mask & (1u64 << i)) != 0
            && w != 0
            && w != our_cb
            && code_ranges
                .iter()
                .any(|&(at, len)| w >= at && w < at.saturating_add(len))
        {
            return Some((ctx + i * word_size, w));
        }
    }
    None
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "C" fn detour_verify_cb(preverify_ok: i32, x509_ctx: usize) -> i32 {
        let (is_peerparty, game_cb) = CONNECT_CTX.get();
        if is_peerparty {
            // Trust OpenSSL's real X.509 verification against PeerParty's session Root CA
            // without running the game's custom CA-pinning callback.
            return preverify_ok;
        }
        if game_cb != 0 {
            // SAFETY: `game_cb` was captured from the game's `SSL_CTX_set_verify` call.
            let cb: VerifyCbFn = unsafe { std::mem::transmute(game_cb) };
            // SAFETY: Forwarding OpenSSL's callback arguments to the game's callback.
            unsafe { cb(preverify_ok, x509_ctx) }
        } else {
            preverify_ok
        }
    }
}

fn handle_set_verify(index: usize, ctx: usize, mode: i32, cb: usize) {
    let Some(orig) = OSSL.copies.get(index).and_then(|c| c.set_verify.get()) else {
        return;
    };
    let mut effective_cb = cb;
    if ctx != 0 {
        let mut t = crate::sys::lock(&OSSL.tracked);
        let our_cb = detour_verify_cb as *const () as usize;
        if cb != 0 && cb != our_cb {
            t.ctx_ca_loaded.remove(&ctx);
            // Never clear existing ctx_verify_cb entries: their SSL_CTX still holds
            // detour_verify_cb, and dropping their callback would silently bypass pinning
            // on external hosts. When full, leave new contexts unwrapped instead.
            if let Some(slot) = t.ctx_verify_cb.get_mut(&ctx) {
                *slot = cb;
                effective_cb = our_cb;
            } else if t.ctx_verify_cb.len() < MAX_TRACKED {
                t.ctx_verify_cb.insert(ctx, cb);
                effective_cb = our_cb;
            }
        } else if cb == 0 {
            t.ctx_verify_cb.remove(&ctx);
            t.ctx_app_verify.remove(&ctx);
            t.ctx_ca_loaded.remove(&ctx);
            if let Some(mask) = zero_word_mask(ctx) {
                let t = &mut *t;
                track_fifo(&mut t.ctx_zero_mask, &mut t.ctx_zero_mask_order, ctx, mask);
            }
        }
    }
    // SAFETY: Forwarding `ctx`, `mode`, and `effective_cb` to the original `SSL_CTX_set_verify`.
    unsafe { orig.call(ctx, mode, effective_cb) };
}

fn handle_ssl_new(index: usize, ctx: usize) -> usize {
    let Some((copy, orig)) = OSSL
        .copies
        .get(index)
        .and_then(|c| Some((c, c.ssl_new.get()?)))
    else {
        return 0;
    };
    // SAFETY: Forwarding `ctx` to the original `SSL_new`.
    let ssl = unsafe { orig.call(ctx) };
    if ssl != 0 && ctx != 0 {
        let mut t = crate::sys::lock(&OSSL.tracked);
        let t = &mut *t;
        track_fifo(&mut t.ssl_to_ctx, &mut t.ssl_to_ctx_order, ssl, ctx);
        if let Some(cb) = t.ctx_verify_cb.get(&ctx).copied() {
            // Never wipe ssl_verify_cb: live SSL handles on wrapped contexts rely on it
            // to invoke the game's callback for external hosts.
            t.ssl_verify_cb.insert(ssl, cb);
        } else {
            t.ssl_verify_cb.remove(&ssl);
        }
        let app_cb = if let Some(zero_mask) = t.ctx_zero_mask.remove(&ctx) {
            copy.code_ranges
                .get()
                .and_then(|r| find_new_ctx_code_cb(ctx, zero_mask, r))
                .inspect(|&cb| {
                    track_fifo(&mut t.ctx_app_verify, &mut t.ctx_app_verify_order, ctx, cb);
                })
        } else {
            t.ctx_app_verify.get(&ctx).copied()
        };
        if let Some(app_cb) = app_cb {
            track_fifo(
                &mut t.ssl_app_verify,
                &mut t.ssl_app_verify_order,
                ssl,
                app_cb,
            );
        } else {
            t.ssl_app_verify.remove(&ssl);
        }
        t.peerparty_ssls.remove(&ssl);
    }
    ssl
}

fn handle_ssl_ctrl(index: usize, ssl: usize, cmd: i32, larg: isize, parg: usize) -> isize {
    if cmd == SSL_CTRL_SET_TLSEXT_HOSTNAME
        && larg == TLSEXT_NAMETYPE_HOST_NAME
        && ssl != 0
        && parg != 0
    {
        maybe_trust_peerparty_ca(index, ssl, parg);
    }
    let Some(orig) = OSSL.copies.get(index).and_then(|c| c.ssl_ctrl.get()) else {
        return 0;
    };
    // SAFETY: Forwarding caller arguments to the original `SSL_ctrl`.
    unsafe { orig.call(ssl, cmd, larg, parg) }
}

fn handle_ssl_connect(index: usize, ssl: usize) -> i32 {
    let Some(orig) = OSSL.copies.get(index).and_then(|c| c.ssl_connect.get()) else {
        return -1;
    };
    let (is_peerparty, game_cb, app_verify, ext_app_verify) = {
        let t = crate::sys::lock(&OSSL.tracked);
        let app = t.ssl_app_verify.get(&ssl).copied();
        let ext = app.map(|a| a.0).or_else(|| {
            t.ssl_to_ctx
                .get(&ssl)
                .and_then(|ctx| t.ctx_app_verify.get(ctx).map(|a| a.0))
        });
        (
            t.peerparty_ssls.contains(&ssl),
            t.ssl_verify_cb.get(&ssl).copied().unwrap_or(0),
            app,
            ext,
        )
    };
    let _guard = ConnectGuard::enter_with_ext(is_peerparty, game_cb, app_verify, ext_app_verify);
    // SAFETY: Forwarding `ssl` to the original `SSL_connect`.
    let rc = unsafe { orig.call(ssl) };
    if rc == 1 {
        let mut t = crate::sys::lock(&OSSL.tracked);
        t.peerparty_ssls.remove(&ssl);
        t.ssl_app_verify.remove(&ssl);
    }
    rc
}

fn maybe_trust_peerparty_ca(index: usize, ssl: usize, host_ptr: usize) {
    let (ctx, already_loaded) = {
        let t = crate::sys::lock(&OSSL.tracked);
        let Some(ctx) = t.ssl_to_ctx.get(&ssl).copied() else {
            return;
        };
        (ctx, t.ctx_ca_loaded.contains_key(&ctx))
    };
    let Some(host) = crate::sys::read::utf8(host_ptr, 512) else {
        return;
    };
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() || !super::hooks::answered_here(&host) {
        return;
    }
    if already_loaded {
        let mut t = crate::sys::lock(&OSSL.tracked);
        t.ssl_to_ctx.remove(&ssl);
        t.insert_peerparty_ssl(ssl);
        return;
    }
    let copy = match OSSL.copies.get(index) {
        Some(c) if c.load_verify_locations.load(Ordering::Acquire) != 0 => c,
        _ => return,
    };
    let load_addr = copy.load_verify_locations.load(Ordering::Acquire);
    let Some(pem_path) = super::hooks::session_ca_pem_path() else {
        return;
    };
    // SAFETY: `load_addr` is the discovered `SSL_CTX_load_verify_locations` address.
    let load_fn: LoadVerifyLocationsFn = unsafe { std::mem::transmute(load_addr) };
    // SAFETY: `ctx` is the `SSL_CTX` recorded for `ssl`, and `pem_path` is a live C string.
    let rc = unsafe { load_fn(ctx, pem_path.as_ptr(), std::ptr::null()) };
    if rc == 1 {
        let mut t = crate::sys::lock(&OSSL.tracked);
        t.ssl_to_ctx.remove(&ssl);
        t.insert_peerparty_ssl(ssl);
        let t = &mut *t;
        track_fifo(&mut t.ctx_ca_loaded, &mut t.ctx_ca_loaded_order, ctx, ());
    }
    let label = copy.label();
    crate::log::throttled_key(("curl ossl ca", label, &host), 1, |_| {
        log!(
            "curl {label}: {host} is answered here; loaded PeerParty session Root CA into static OpenSSL context (rc={rc})"
        );
    });
}

#[cfg(target_arch = "x86_64")]
#[repr(C)]
struct RuntimeFunction {
    begin_address: u32,
    end_address: u32,
    unwind_data: u32,
}

#[cfg(target_arch = "x86_64")]
unsafe extern "system" {
    fn RtlLookupFunctionEntry(
        control_pc: u64,
        image_base: *mut u64,
        history_table: *mut core::ffi::c_void,
    ) -> *const RuntimeFunction;
}

fn pin_if_outside_loader(base: usize) -> Option<Option<crate::sys::win::PinnedModule>> {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GetModuleHandleExW,
    };
    if base < 0x1_0000 {
        return None;
    }
    if super::hooks::in_loader() {
        return crate::sys::read::readable(base, 64).then_some(None);
    }
    let mut h = std::ptr::null_mut();
    // SAFETY: With `FROM_ADDRESS`, `base` is treated as a module address and `h` is out.
    if unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
            base as *const u16,
            &mut h,
        )
    } == 0
    {
        return None;
    }
    let guard = crate::sys::win::PinnedModule(h);
    (h as usize == base).then_some(Some(guard))
}

fn find_all_bytes(hay: &[u8], needle: &[u8]) -> Vec<usize> {
    let mut out = Vec::new();
    let Some(&first) = needle.first() else {
        return out;
    };
    if hay.len() < needle.len() {
        return out;
    }
    let last = hay.len() - needle.len();
    let mut from = 0;
    while from <= last {
        let Some(i) = hay
            .get(from..=last)
            .and_then(|s| s.iter().position(|&b| b == first))
        else {
            break;
        };
        let start = from + i;
        if hay.get(start..start + needle.len()) == Some(needle) {
            out.push(start);
        }
        from = start + 1;
    }
    out
}

fn find_all_in_data(base: usize, needle: &[u8]) -> Vec<usize> {
    let mut out = Vec::new();
    // SAFETY: `base` is a pinned loaded PE module base.
    let Ok(ranges) = (unsafe { pe::data_ranges(base as *const u8) }) else {
        return out;
    };
    for (at, len) in ranges {
        if len > MAX_DATA_SECTION_SCAN || !crate::sys::read::readable(at, len) {
            continue;
        }
        // SAFETY: `at..at+len` was verified readable and belongs to the pinned module.
        let hay = unsafe { std::slice::from_raw_parts(at as *const u8, len) };
        for off in find_all_bytes(hay, needle) {
            out.push(at + off);
        }
    }
    out
}

/// Returns true if the module at `base` contains static libcurl OpenSSL diagnostic strings.
pub fn has_static_ossl_curl(base: usize) -> bool {
    let Some(_pin) = pin_if_outside_loader(base) else {
        return false;
    };
    !find_all_in_data(base, SNI_WARN_ANCHOR).is_empty()
}

#[cfg(target_arch = "x86_64")]
fn function_bounds(base: usize, pc: usize) -> Option<(usize, usize)> {
    let mut img_base = 0u64;
    // SAFETY: `img_base` is a valid out-parameter and `history_table` is null.
    let rf = unsafe { RtlLookupFunctionEntry(pc as u64, &mut img_base, std::ptr::null_mut()) };
    if rf.is_null() || img_base as usize != base {
        return None;
    }
    // SAFETY: `rf` is non-null and points into the pinned module's `.pdata` section.
    let rf = unsafe { &*rf };
    let start = base.checked_add(rf.begin_address as usize)?;
    let end = base.checked_add(rf.end_address as usize)?;
    (end > start && pc >= start && pc < end).then_some((start, end))
}

#[cfg(target_arch = "x86_64")]
fn find_lea_in_slice(slice_va: usize, code: &[u8], targets: &[usize]) -> Option<usize> {
    if code.len() < 7 || targets.is_empty() {
        return None;
    }
    for i in 0..=code.len() - 7 {
        if let Some(&[b0, 0x8D, modrm, d0, d1, d2, d3]) = code.get(i..i + 7)
            && (b0 == 0x48 || b0 == 0x4C)
            && (modrm & 0xC7) == 0x05
        {
            let disp = i32::from_le_bytes([d0, d1, d2, d3]);
            let target = (slice_va + i + 7).wrapping_add_signed(disp as isize);
            if targets.contains(&target) {
                return Some(slice_va + i);
            }
        }
    }
    None
}

#[cfg(target_arch = "x86_64")]
fn in_code_ranges(addr: usize, code_ranges: &[(usize, usize)]) -> bool {
    code_ranges
        .iter()
        .any(|&(at, len)| addr >= at && addr < at.saturating_add(len))
}

/// Scans the `window` bytes immediately preceding `lea_va` inside `func_start..func_end`
/// and returns the target of the last direct `CALL rel32` (`0xE8`) whose destination is
/// a valid code address outside `func_start..func_end`.
#[cfg(target_arch = "x86_64")]
fn last_call_before(
    func_start: usize,
    func_end: usize,
    lea_va: usize,
    window: usize,
    code_ranges: &[(usize, usize)],
) -> Option<usize> {
    let scan_start = lea_va.saturating_sub(window).max(func_start);
    let len = lea_va.checked_sub(scan_start)?;
    if len < 5 || !crate::sys::read::readable(scan_start, len) {
        return None;
    }
    // SAFETY: `scan_start..scan_start+len` was verified readable inside the pinned module.
    let code = unsafe { std::slice::from_raw_parts(scan_start as *const u8, len) };
    let mut found = None;
    for i in 0..=code.len() - 5 {
        if let Some(&[0xE8, d0, d1, d2, d3]) = code.get(i..i + 5) {
            let disp = i32::from_le_bytes([d0, d1, d2, d3]);
            let target = (scan_start + i + 5).wrapping_add_signed(disp as isize);
            if in_code_ranges(target, code_ranges) && !(target >= func_start && target < func_end) {
                found = Some(target);
            }
        }
    }
    found
}

/// Locates `SSL_connect` before `lea_va` (`"SSL certificate problem: %s"`) inside
/// `ossl_connect_step2`: the last `CALL rel32` followed shortly by `cmp eax, 1` (`83 f8 01`).
/// Scans backward up to 512 bytes from `lea_va` (clamped to the containing code section)
/// because MSVC PGO/hot-cold splitting can place `lea_va` in a chained `.pdata` region
/// separate from the top of `ossl_connect_step2`.
#[cfg(target_arch = "x86_64")]
fn find_ssl_connect_before(
    range_start: usize,
    lea_va: usize,
    code_ranges: &[(usize, usize)],
) -> Option<usize> {
    let scan_start = lea_va.saturating_sub(512).max(range_start);
    let scan_len = lea_va.checked_sub(scan_start)?;
    if scan_len < 12 || !crate::sys::read::readable(scan_start, scan_len) {
        return None;
    }
    // SAFETY: `scan_start..scan_start+scan_len` was verified readable inside the pinned module.
    let code = unsafe { std::slice::from_raw_parts(scan_start as *const u8, scan_len) };
    let mut found = None;
    for i in 0..=code.len() - 8 {
        if let Some(&[0xE8, d0, d1, d2, d3]) = code.get(i..i + 5) {
            let disp = i32::from_le_bytes([d0, d1, d2, d3]);
            let target = (scan_start + i + 5).wrapping_add_signed(disp as isize);
            if in_code_ranges(target, code_ranges)
                && !(target >= scan_start && target < lea_va)
                && code
                    .get(i + 5..(i + 20).min(code.len()))
                    .is_some_and(|a| a.windows(3).any(|w| w == [0x83, 0xF8, 0x01]))
            {
                found = Some(target);
            }
        }
    }
    found
}

/// Discovered OpenSSL function addresses inside a statically-linked libcurl module.
#[derive(Clone, Copy, Debug)]
pub struct OsslTargets {
    pub step1: usize,
    pub ssl_new: usize,
    pub ssl_ctrl: usize,
    pub load_verify_locations: usize,
    pub set_verify: Option<usize>,
    pub ssl_connect: Option<usize>,
}

/// Discovers `SSL_new`, `SSL_ctrl`, `SSL_CTX_load_verify_locations`, `SSL_CTX_set_verify`,
/// and `SSL_connect` from `ossl_connect_step1` / `ossl_connect_step2` in `base`.
#[cfg(target_arch = "x86_64")]
pub fn find_ossl_targets(base: usize) -> Option<OsslTargets> {
    let _pin = pin_if_outside_loader(base)?;
    let sni_addrs = find_all_in_data(base, SNI_WARN_ANCHOR);
    if sni_addrs.is_empty() {
        return None;
    }
    // SAFETY: `base` is a pinned loaded PE module base.
    let code_ranges = unsafe { pe::code_ranges(base as *const u8).ok()? };

    let mut sni_lea_va = None;
    for &(at, len) in &code_ranges {
        if len < 7 || !crate::sys::read::readable(at, len) {
            continue;
        }
        // SAFETY: `at..at+len` was verified readable inside the pinned module.
        let code = unsafe { std::slice::from_raw_parts(at as *const u8, len) };
        if let Some(lea) = find_lea_in_slice(at, code, &sni_addrs) {
            sni_lea_va = Some(lea);
            break;
        }
    }
    let sni_lea_va = sni_lea_va?;
    let (func_start, func_end) = function_bounds(base, sni_lea_va)?;
    let func_len = func_end.checked_sub(func_start)?;
    if func_len > 64 * 1024 || !crate::sys::read::readable(func_start, func_len) {
        return None;
    }
    // SAFETY: `func_start..func_end` was verified readable inside the pinned module.
    let func_code = unsafe { std::slice::from_raw_parts(func_start as *const u8, func_len) };

    let ssl_new_addrs = find_all_in_data(base, SSL_NEW_ERR_ANCHOR);
    let verify_loc_addrs = find_all_in_data(base, VERIFY_LOC_ERR_ANCHOR);
    let ssl_new_lea = find_lea_in_slice(func_start, func_code, &ssl_new_addrs)?;
    let verify_loc_lea = find_lea_in_slice(func_start, func_code, &verify_loc_addrs)?;

    let ssl_ctrl = last_call_before(func_start, func_end, sni_lea_va, 48, &code_ranges)?;
    let ssl_new = last_call_before(func_start, func_end, ssl_new_lea, 64, &code_ranges)?;
    let load_verify_locations =
        last_call_before(func_start, func_end, verify_loc_lea, 96, &code_ranges)?;

    if ssl_ctrl == ssl_new || ssl_ctrl == load_verify_locations || ssl_new == load_verify_locations
    {
        return None;
    }

    let fsslctx_addrs = find_all_in_data(base, FSSLCTX_ERR_ANCHOR);
    let set_verify = find_lea_in_slice(func_start, func_code, &fsslctx_addrs)
        .and_then(|lea| last_call_before(func_start, func_end, lea, 64, &code_ranges));

    let ssl_connect = find_all_in_data(base, CERT_PROBLEM_ANCHOR)
        .into_iter()
        .find_map(|addr| {
            for &(at, len) in &code_ranges {
                if len < 7 || !crate::sys::read::readable(at, len) {
                    continue;
                }
                // SAFETY: `at..at+len` was verified readable inside the pinned module.
                let code = unsafe { std::slice::from_raw_parts(at as *const u8, len) };
                if let Some(lea) = find_lea_in_slice(at, code, &[addr]) {
                    return find_ssl_connect_before(at, lea, &code_ranges);
                }
            }
            None
        });

    Some(OsslTargets {
        step1: func_start,
        ssl_new,
        ssl_ctrl,
        load_verify_locations,
        set_verify,
        ssl_connect,
    })
}

#[cfg(not(target_arch = "x86_64"))]
pub fn find_ossl_targets(_base: usize) -> Option<OsslTargets> {
    None
}

/// Attempts to install static OpenSSL SNI CA-injection hooks for `base`. Returns true
/// when hooks were installed (or already installed for this module).
pub fn install_ossl(base: usize, module: &str, late: bool) -> bool {
    let Some(t) = find_ossl_targets(base) else {
        return false;
    };
    {
        let mut bases = crate::sys::lock(&OSSL.hooked_bases);
        if bases.contains(&base) {
            return true;
        }
        bases.push(base);
    }
    let Ok(i) = OSSL
        .used
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |u| {
            (u < OSSL_MAX).then_some(u + 1)
        })
    else {
        crate::sys::lock(&OSSL.hooked_bases).retain(|&b| b != base);
        log!("curl {module}: more than {OSSL_MAX} static OpenSSL modules; not hooked");
        return true;
    };
    let (Some(copy), Some(&new_d), Some(&ctrl_d), Some(&conn_d), Some(&sv_d)) = (
        OSSL.copies.get(i),
        SSL_NEW_DETOURS.get(i),
        SSL_CTRL_DETOURS.get(i),
        SSL_CONNECT_DETOURS.get(i),
        SET_VERIFY_DETOURS.get(i),
    ) else {
        crate::sys::lock(&OSSL.hooked_bases).retain(|&b| b != base);
        return true;
    };
    let _ = copy.module.set(module.to_string());
    // SAFETY: `base` is a loaded PE module base whose targets were just discovered.
    if let Ok(ranges) = unsafe { pe::code_ranges(base as *const u8) } {
        let _ = copy.code_ranges.set(ranges);
    }
    copy.load_verify_locations
        .store(t.load_verify_locations, Ordering::Release);
    /// # Safety
    /// Caller guarantees `at` is a discovered function entry matching `F`.
    unsafe fn arm<F: retour::Function + Copy + Send>(
        slot: &DetourSlot<F>,
        at: usize,
        d: F,
        name: &str,
        late: bool,
    ) -> bool {
        // SAFETY: Forwarded from caller's safety contract.
        unsafe { slot.try_arm_at(at, d, "curl", name, late) == Armed::Hooked }
    }
    // SAFETY: `t.ssl_new` was discovered by signature match for `SSL_new`.
    let new_ok = unsafe { arm(&copy.ssl_new, t.ssl_new, new_d, "SSL_new", late) };
    // SAFETY: `t.ssl_ctrl` was discovered by signature match for `SSL_ctrl`.
    let ctrl_ok = unsafe { arm(&copy.ssl_ctrl, t.ssl_ctrl, ctrl_d, "SSL_ctrl", late) };
    let (mut sv_ok, mut conn_ok) = (false, false);
    if let (Some(sv), Some(conn)) = (t.set_verify, t.ssl_connect) {
        // SAFETY: `conn` was discovered by signature match for `SSL_connect`.
        conn_ok = unsafe { arm(&copy.ssl_connect, conn, conn_d, "SSL_connect", late) };
        // SAFETY: `sv` was discovered by signature match for `SSL_CTX_set_verify`.
        sv_ok = conn_ok && unsafe { arm(&copy.set_verify, sv, sv_d, "SSL_CTX_set_verify", late) };
    }
    log!(
        "curl {module}: static OpenSSL via ossl_connect_step1 +{:#x} (SSL_new +{:#x} ok={new_ok}, SSL_ctrl +{:#x} ok={ctrl_ok}, load_verify +{:#x}, set_verify ok={sv_ok}, SSL_connect ok={conn_ok})",
        t.step1 - base,
        t.ssl_new - base,
        t.ssl_ctrl - base,
        t.load_verify_locations - base
    );
    true
}

#[cfg(test)]
#[path = "auto_tests.rs"]
mod tests;
