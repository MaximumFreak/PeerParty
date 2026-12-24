//! Winsock and `dnsapi` detour entry points (`ffi_fn!`).

use super::records::{
    CHARSET_UNICODE, DnsQueryRequest, DnsQueryResult, dns_answer, dns_probe_answer,
    note_dns_records, note_hostent,
};
use super::{
    HOOKS, LastErrorGuard, dns_query_impl, gai_impl, gaiex_impl, host_a, host_w, log, probe_a,
    redirect, redirect_a,
};

thread_local! {
    /// Set while an outer cooperative DNS detour chains through a third-party patch.
    static IN_DNS_OUTER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_gai(
        node: *const i8,
        service: *const i8,
        hints: *const core::ffi::c_void,
        result: *mut *mut u8,
    ) -> i32  {
        let Some(hook) = HOOKS.gai.get() else { return 11001 };
        if IN_DNS_OUTER.with(|f| f.get()) {
            // SAFETY: Inner pass-through while outer detour chains through a third-party hook.
            return unsafe { hook.call(node, service, hints, result) };
        }
        // SAFETY: Forwards caller-provided Winsock arguments directly to the real `getaddrinfo`.
        unsafe { gai_impl("dns getaddrinfo", node, service, result, |n| hook.call(n, service, hints, result)) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_gai_outer(
        node: *const i8, service: *const i8, hints: *const core::ffi::c_void, result: *mut *mut u8,
    ) -> i32  {
        let Some(hook) = HOOKS.gai.get() else { return 11001 };
        // SAFETY: Pass-through if a third-party hook re-enters the exported `getaddrinfo`.
        if IN_DNS_OUTER.with(|f| f.get()) { return unsafe { hook.call(node, service, hints, result) }; }
        if !node.is_null() && redirect(&host_a(node)).is_some() {
            // SAFETY: Redirected PeerParty host bypasses third-party DNS patch via clean trampoline.
            return unsafe { gai_impl("dns getaddrinfo", node, service, result, |n| hook.call(n, service, hints, result)) };
        }
        crate::sys::detour::with_reentry_guard(&IN_DNS_OUTER, || {
            // SAFETY: Non-PeerParty host chains through the third-party DNS hook.
            HOOKS.gai.call_chained(11001, |next| unsafe { next.call(node, service, hints, result) })
        })
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_gaiw(
        node: *const u16,
        service: *const u16,
        hints: *const core::ffi::c_void,
        result: *mut *mut u8,
    ) -> i32  {
        let Some(hook) = HOOKS.gaiw.get() else { return 11001 };
        if IN_DNS_OUTER.with(|f| f.get()) {
            // SAFETY: Inner pass-through while outer detour chains through a third-party hook.
            return unsafe { hook.call(node, service, hints, result) };
        }
        // SAFETY: Forwards caller-provided Winsock arguments directly to the real `GetAddrInfoW`.
        unsafe { gai_impl("dns GetAddrInfoW", node, service, result, |n| hook.call(n, service, hints, result)) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_gaiw_outer(
        node: *const u16, service: *const u16, hints: *const core::ffi::c_void, result: *mut *mut u8,
    ) -> i32  {
        let Some(hook) = HOOKS.gaiw.get() else { return 11001 };
        // SAFETY: Pass-through if a third-party hook re-enters the exported `GetAddrInfoW`.
        if IN_DNS_OUTER.with(|f| f.get()) { return unsafe { hook.call(node, service, hints, result) }; }
        if !node.is_null() && redirect(&host_w(node)).is_some() {
            // SAFETY: Redirected PeerParty host bypasses third-party DNS patch via clean trampoline.
            return unsafe { gai_impl("dns GetAddrInfoW", node, service, result, |n| hook.call(n, service, hints, result)) };
        }
        crate::sys::detour::with_reentry_guard(&IN_DNS_OUTER, || {
            // SAFETY: Non-PeerParty host chains through the third-party DNS hook.
            HOOKS.gaiw.call_chained(11001, |next| unsafe { next.call(node, service, hints, result) })
        })
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_gaiexw(
        name: *const u16, service: *const u16, namespace: u32,
        nsp: *mut core::ffi::c_void, hints: *const core::ffi::c_void, result: *mut *mut u8,
        timeout: *mut core::ffi::c_void, overlapped: *mut core::ffi::c_void,
        completion: *mut core::ffi::c_void, handle: *mut *mut core::ffi::c_void,
    ) -> i32  {
        let Some(hook) = HOOKS.gaiexw.get() else { return 11001 };
        if IN_DNS_OUTER.with(|f| f.get()) {
            // SAFETY: Inner pass-through while outer detour chains through a third-party hook.
            return unsafe {
                hook.call(name, service, namespace, nsp, hints, result, timeout, overlapped, completion, handle)
            };
        }
        // SAFETY: Forwards caller-provided Winsock arguments directly to the real `GetAddrInfoExW`.
        unsafe {
            gaiex_impl("dns GetAddrInfoExW", name, service, result, overlapped, |n| {
                hook.call(n, service, namespace, nsp, hints, result, timeout, overlapped, completion, handle)
            })
        }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_gaiexw_outer(
        name: *const u16, service: *const u16, namespace: u32,
        nsp: *mut core::ffi::c_void, hints: *const core::ffi::c_void, result: *mut *mut u8,
        timeout: *mut core::ffi::c_void, overlapped: *mut core::ffi::c_void,
        completion: *mut core::ffi::c_void, handle: *mut *mut core::ffi::c_void,
    ) -> i32  {
        let Some(hook) = HOOKS.gaiexw.get() else { return 11001 };
        // SAFETY: Pass-through if a third-party hook re-enters the exported `GetAddrInfoExW`.
        if IN_DNS_OUTER.with(|f| f.get()) { return unsafe { hook.call(name, service, namespace, nsp, hints, result, timeout, overlapped, completion, handle) }; }
        if !name.is_null() && redirect(&host_w(name)).is_some() {
            // SAFETY: Redirected PeerParty host bypasses third-party DNS patch via clean trampoline.
            return unsafe {
                gaiex_impl("dns GetAddrInfoExW", name, service, result, overlapped, |n| {
                    hook.call(n, service, namespace, nsp, hints, result, timeout, overlapped, completion, handle)
                })
            };
        }
        crate::sys::detour::with_reentry_guard(&IN_DNS_OUTER, || {
            // SAFETY: Non-PeerParty host chains through the third-party DNS hook.
            HOOKS.gaiexw.call_chained(11001, |next| unsafe {
                next.call(name, service, namespace, nsp, hints, result, timeout, overlapped, completion, handle)
            })
        })
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_dnsa(
        name: *const i8,
        ty: u16,
        options: u32,
        extra: *mut core::ffi::c_void,
        results: *mut *mut core::ffi::c_void,
        reserved: *mut *mut core::ffi::c_void,
    ) -> i32  {
        let Some(hook) = HOOKS.dnsa.get() else { return 9003 };
        // SAFETY: Forwards caller-provided `dnsapi` arguments directly to the real `DnsQuery_A`.
        unsafe { dns_query_impl("dns DnsQuery_A", name, ty, results, || hook.call(name, ty, options, extra, results, reserved)) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_dnsw(
        name: *const u16,
        ty: u16,
        options: u32,
        extra: *mut core::ffi::c_void,
        results: *mut *mut core::ffi::c_void,
        reserved: *mut *mut core::ffi::c_void,
    ) -> i32  {
        let Some(hook) = HOOKS.dnsw.get() else { return 9003 };
        // SAFETY: Forwards caller-provided `dnsapi` arguments directly to the real `DnsQuery_W`.
        unsafe { dns_query_impl("dns DnsQuery_W", name, ty, results, || hook.call(name, ty, options, extra, results, reserved)) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_gaiexa(
        name: *const i8,
        service: *const i8,
        namespace: u32,
        nsp: *mut core::ffi::c_void,
        hints: *const core::ffi::c_void,
        result: *mut *mut u8,
        timeout: *mut core::ffi::c_void,
        overlapped: *mut core::ffi::c_void,
        completion: *mut core::ffi::c_void,
        handle: *mut *mut core::ffi::c_void,
    ) -> i32  {
        let Some(hook) = HOOKS.gaiexa.get() else { return 11001 };
        // SAFETY: Forwards caller-provided Winsock arguments directly to the real `GetAddrInfoExA`.
        unsafe {
            gaiex_impl("dns GetAddrInfoExA", name, service, result, overlapped, |n| {
                hook.call(n, service, namespace, nsp, hints, result, timeout, overlapped, completion, handle)
            })
        }
    }
}

pub(super) fn ghbn_lookup_host(name: *const i8, host: &str) -> &str {
    // WinSock gethostbyname(NULL) resolves the local host, identical to gethostbyname("").
    if name.is_null() { "" } else { host }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_ghbn(name: *const i8) -> *mut u8 {
        let Some(hook) = HOOKS.ghbn.get() else {
            return std::ptr::null_mut();
        };
        let host = host_a(name);
        // gethostbyname takes a dotted address too; NULL and "" both resolve the local host.
        let redirected = redirect_a(ghbn_lookup_host(name, &host));
        // SAFETY: Forwards `redirected` (static interned C string) or caller's `name` to real `gethostbyname`.
        let mut r = unsafe { hook.call(redirected.unwrap_or(name)) };
        if r.is_null()
            && redirected.is_none()
            && !name.is_null()
            && let Some(probe) = probe_a(&host)
        {
            // SAFETY: `probe` is a static interned C string.
            r = unsafe { hook.call(probe) };
        }
        let _err = LastErrorGuard::new();
        if !r.is_null() {
            note_hostent(r);
        }
        log::throttled_key(("dns gethostbyname", &host), 4, |n| {
            log!("dns gethostbyname n={n} host={host} -> {}", if r.is_null() { "failed" } else { "found" });
        });
        r
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_dnsex(req: *const DnsQueryRequest, res: *mut DnsQueryResult, cancel: *mut core::ffi::c_void) -> i32 {
        let Some(hook) = HOOKS.dnsex.get() else { return 9003 };
        if !req.is_null() && !res.is_null() {
            // SAFETY: `req` is non-null and points to a valid `DnsQueryRequest` per `DnsQueryEx` contract.
            let (name, ty) = unsafe { ((*req).name, (*req).ty) };
            let host = host_w(name);
            if !name.is_null()
                && let Some(answer) = dns_answer(&host, ty, name.cast(), CHARSET_UNICODE)
            {
                // Answered at once: a request with a callback may complete synchronously.
                log!("dns DnsQueryEx host={host} type={ty} -> answered here");
                let (status, records) = match answer {
                    Ok(r) => (0, r),
                    Err(code) => (code, std::ptr::null_mut()),
                };
                // SAFETY: `res` is non-null and writable per `DnsQueryEx` contract.
                unsafe { ((*res).status, (*res).records) = (status, records) };
                return status;
            }
        }
        // SAFETY: Forwards caller-provided `DnsQueryEx` arguments directly to the real function.
        let rc = unsafe { hook.call(req, res, cancel) };
        let _err = LastErrorGuard::new();
        if rc != 0
            && !req.is_null()
            && !res.is_null()
            // SAFETY: `req` is non-null and points to a valid `DnsQueryRequest`.
            && unsafe { (*req).callback.is_null() }
        {
            // SAFETY: `req` is non-null and points to a valid `DnsQueryRequest`.
            let (name, ty) = unsafe { ((*req).name, (*req).ty) };
            let host = host_w(name);
            if !name.is_null()
                && let Some(answer) = dns_probe_answer(&host, ty, name.cast(), CHARSET_UNICODE)
            {
                let (status, records) = match answer {
                    Ok(r) => (0, r),
                    Err(code) => (code, std::ptr::null_mut()),
                };
                // SAFETY: `res` is non-null and writable per `DnsQueryEx` contract.
                unsafe { ((*res).status, (*res).records) = (status, records) };
                return status;
            }
        }
        if rc == 0 && !res.is_null() {
            // SAFETY: `res` is non-null and `hook.call` succeeded, initializing `(*res).records`.
            note_dns_records(unsafe { (*res).records });
        }
        rc
    }
}
