use std::ptr;

use windows_sys::Win32::Security::Cryptography::{CERT_CONTEXT, CryptEncodeObjectEx};

use crate::log;
use crate::sys::pe::Export;
use crate::sys::win::LastErrorGuard;

use super::{Cert, STATE, X509_ASN_ENCODING, cert};

// ---- trust: crypt32's CertGetCertificateChain ----

pub(super) type GetChainFn = unsafe extern "system" fn(
    isize,
    *const CERT_CONTEXT,
    *const core::ffi::c_void,
    *mut core::ffi::c_void,
    *const core::ffi::c_void,
    u32,
    *const core::ffi::c_void,
    *mut *mut core::ffi::c_void,
) -> i32;

/// Notes crypt32's `CertGetCertificateChain` without touching it; it's hooked only once
/// the local HTTPS server starts (`arm_crypt32`), for compatibility, and then changes
/// the chain only for PeerParty's own certificate.
pub(crate) fn note_crypt32(exports: &[Export]) -> bool {
    let Some(e) = exports.iter().find(|e| e.name == "CertGetCertificateChain") else {
        return false;
    };
    STATE
        .chain_target
        .store(e.addr as usize, std::sync::atomic::Ordering::Relaxed);
    true
}

/// Hooks the noted `CertGetCertificateChain` (once). 1 if it's hooked now.
pub(crate) fn arm_crypt32() -> usize {
    if STATE.get_chain.is_armed() {
        return 1;
    }
    let addr = STATE
        .chain_target
        .load(std::sync::atomic::Ordering::Relaxed);
    usize::from(
        STATE
            .get_chain
            .arm_at(addr, detour_get_chain, "https", "CertGetCertificateChain"),
    )
}

/// Whether a DER-encoded certificate is the server's own (for the GDK's pin check,
/// xboxlive/ui.rs, and the client's refusal to talk to itself).
pub(crate) fn is_peerparty(cert_der: &[u8]) -> bool {
    is_ours_der(cert_der).is_some()
}

/// The certificate's public key as curl's `CURLOPT_PINNEDPUBLICKEY` takes it: `sha256//`
/// and the base64 of the SHA-256 of its DER SubjectPublicKeyInfo. A curl whose own
/// certificate checks are off for PeerParty's hosts still talks only to the server with
/// this key (curl/tls.rs).
pub(crate) fn curl_pin() -> Option<&'static std::ffi::CStr> {
    STATE
        .pin
        .get_or_init(|| {
            let c = cert()?;
            let der = public_key_info(&c)?;
            let hash = crate::util::crypto::sha256(&der);
            std::ffi::CString::new(format!("sha256//{}", crate::util::encoding::base64(&hash))).ok()
        })
        .as_deref()
}

/// The certificate's SubjectPublicKeyInfo, DER-encoded.
pub(super) fn public_key_info(cert: &Cert) -> Option<Vec<u8>> {
    use windows_sys::Win32::Security::Cryptography::X509_PUBLIC_KEY_INFO;
    if cert.context.is_null() {
        return None;
    }
    // SAFETY: the context is the certificate made in make_cert, never freed.
    let info = unsafe { (*cert.context).pCertInfo };
    if info.is_null() {
        return None;
    }
    // SAFETY: `info` was verified non-null and belongs to `cert.context`.
    let spki = unsafe { &raw const (*info).SubjectPublicKeyInfo };
    let mut len = 0u32;
    // SAFETY: `spki` is valid for encoding; first call queries required length, second writes into `der` of size `len`.
    unsafe {
        if CryptEncodeObjectEx(
            X509_ASN_ENCODING,
            X509_PUBLIC_KEY_INFO,
            spki.cast(),
            0,
            ptr::null(),
            ptr::null_mut(),
            &mut len,
        ) == 0
        {
            return None;
        }
        let mut der = vec![0u8; len as usize];
        if CryptEncodeObjectEx(
            X509_ASN_ENCODING,
            X509_PUBLIC_KEY_INFO,
            spki.cast(),
            0,
            ptr::null(),
            der.as_mut_ptr().cast(),
            &mut len,
        ) == 0
        {
            return None;
        }
        der.truncate(len as usize);
        Some(der)
    }
}

pub(super) fn is_ours_der(bytes: &[u8]) -> Option<isize> {
    if bytes.is_empty() {
        return None;
    }
    if let Some(Some(ca)) = STATE.ca.get()
        && ca.encoded.as_slice() == bytes
    {
        return Some(ca.engine);
    }
    crate::sys::lock(&STATE.cert).match_encoded(bytes)
}

pub(super) fn is_ours(context: *const CERT_CONTEXT) -> Option<isize> {
    if context.is_null() {
        return None;
    }
    // SAFETY: `context` was verified non-null and comes from crypt32's `CertGetCertificateChain`.
    let c = unsafe { &*context };
    if c.cbCertEncoded == 0 || c.pbCertEncoded.is_null() {
        return None;
    }
    // SAFETY: `c.pbCertEncoded` points to `c.cbCertEncoded` initialized DER bytes owned by `context`.
    let bytes = unsafe { std::slice::from_raw_parts(c.pbCertEncoded, c.cbCertEncoded as usize) };
    is_ours_der(bytes)
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_get_chain(
        engine: isize,
        context: *const CERT_CONTEXT,
        time: *const core::ffi::c_void,
        store: *mut core::ffi::c_void,
        para: *const core::ffi::c_void,
        flags: u32,
        reserved: *const core::ffi::c_void,
        out: *mut *mut core::ffi::c_void,
    ) -> i32 {
        let engine = {
            let _err = LastErrorGuard::new();
            match is_ours(context) {
                Some(ours) => {
                    crate::log_throttled!(2, |n| {
                        log!("https tls: game checked PeerParty's certificate n={n}, trusted");
                    });
                    ours
                }
                None => engine,
            }
        };
        // SAFETY: Forwards caller-provided `CertGetCertificateChain` arguments (with `engine` possibly replaced by our trusted engine) to the original function.
        STATE.get_chain.call_or(0, |hook| unsafe {
            hook.call(engine, context, time, store, para, flags, reserved, out)
        })
    }
}
