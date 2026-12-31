use std::io;
use std::net::TcpStream;
use std::ptr;

use crate::sys::win::wide;

use super::ca_bundle::{build_ca_bundle_pem, der_to_pem};
use super::mint::make_leaf_cert;
use super::root_store::{CERT_STORE_PROV_SYSTEM_A, CERT_STORE_PROV_SYSTEM_W, MAKING, opens_root};
use super::stream::parse_client_hello_sni;
use super::trust::{is_ours, public_key_info};
use super::*;

use windows_sys::Win32::Security::Credentials::SecHandle;
use windows_sys::Win32::Security::Cryptography::{
    CERT_CHAIN_PARA, CERT_CHAIN_POLICY_PARA, CERT_CHAIN_POLICY_STATUS, CERT_CONTEXT,
    CertCloseStore, CertEnumCertificatesInStore, CertFreeCertificateChain, CertGetCertificateChain,
    CertOpenStore, CertVerifyCertificateChainPolicy,
};

#[repr(C)]
struct SslPolicy {
    size: u32,
    auth_type: u32,
    checks: u32,
    server_name: *const u16,
}

/// The SSL policy verdict (0 = trusted) for our certificate and `host`, the way
/// .NET's SslStream asks: build the chain with the default engine, then check it.
fn verdict(host: &str) -> u32 {
    let cert = cert().unwrap();
    // SAFETY: `CERT_CHAIN_PARA` is a C struct where all-zero is a valid initial state.
    let mut para: CERT_CHAIN_PARA = unsafe { std::mem::zeroed() };
    para.cbSize = std::mem::size_of::<CERT_CHAIN_PARA>() as u32;
    let mut chain = ptr::null_mut();
    // SAFETY: `cert.context` is valid and `para`/`chain` are valid stack pointers for the call.
    let built = unsafe {
        CertGetCertificateChain(
            ptr::null_mut(),
            cert.context,
            ptr::null(),
            ptr::null_mut(),
            &para,
            0,
            ptr::null(),
            &mut chain,
        )
    };
    assert_ne!(built, 0, "{}", io::Error::last_os_error());
    let name = wide(host);
    let mut ssl = SslPolicy {
        size: std::mem::size_of::<SslPolicy>() as u32,
        auth_type: 2, // AUTHTYPE_SERVER
        checks: 0,
        server_name: name.as_ptr(),
    };
    let policy = CERT_CHAIN_POLICY_PARA {
        cbSize: std::mem::size_of::<CERT_CHAIN_POLICY_PARA>() as u32,
        dwFlags: 0,
        pvExtraPolicyPara: &mut ssl as *mut _ as *mut _,
    };
    // SAFETY: `CERT_CHAIN_POLICY_STATUS` is a C struct where all-zero is a valid initial state.
    let mut status: CERT_CHAIN_POLICY_STATUS = unsafe { std::mem::zeroed() };
    status.cbSize = std::mem::size_of::<CERT_CHAIN_POLICY_STATUS>() as u32;
    // SAFETY: `chain` was built successfully above; `policy` and `status` are valid stack pointers.
    let ok = unsafe { CertVerifyCertificateChainPolicy(4 as _, chain, &policy, &mut status) };
    // SAFETY: `chain` is freed exactly once here.
    unsafe { CertFreeCertificateChain(chain) };
    assert_ne!(ok, 0);
    status.dwError
}

/// The pin is Windows' own SHA-256 of the certificate's public key info.
#[test]
fn curls_pin_is_the_certificates_key() {
    use windows_sys::Win32::Security::Cryptography::CryptHashPublicKeyInfo;
    const CALG_SHA_256: u32 = 0x800c;
    let cert = cert().expect("certificate");
    // SAFETY: `cert.context` and its `pCertInfo` are valid for the lifetime of `cert`.
    let spki = unsafe { &raw const (*(*cert.context).pCertInfo).SubjectPublicKeyInfo };
    let mut hash = [0u8; 32];
    let mut len = hash.len() as u32;
    // SAFETY: `spki`, `hash`, and `len` are valid pointers for the duration of the call.
    let ok = unsafe {
        CryptHashPublicKeyInfo(
            0,
            CALG_SHA_256,
            0,
            X509_ASN_ENCODING,
            spki,
            hash.as_mut_ptr(),
            &mut len,
        )
    };
    assert_ne!(ok, 0);
    let pin = curl_pin().expect("pin").to_str().unwrap();
    assert_eq!(
        pin,
        format!("sha256//{}", crate::util::encoding::base64(&hash))
    );
}

#[test]
fn makes_a_certificate_that_only_the_hook_trusts() {
    crate::register_host_services();
    let cert = cert().expect("certificate");
    assert!(!cert.encoded.is_empty());
    assert_eq!(is_ours(cert.context), Some(cert.engine));
    assert_eq!(is_ours(ptr::null()), None);
    // Before the hook Windows doesn't trust it (an untrusted root); after, it does,
    // for PlayFab's names only.
    assert_ne!(verdict("a3cac.playfabapi.com"), 0);
    let crypt32 = crate::watch::modules()
        .into_iter()
        .find(|(_, n)| n.eq_ignore_ascii_case("crypt32.dll"))
        .expect("crypt32 loaded");
    // SAFETY: `crypt32.0` is a loaded module base address from `watch::modules`.
    let table = unsafe { crate::sys::pe::exports(crypt32.0 as *const u8).unwrap() };
    assert!(note_crypt32(&table.code));
    assert_eq!(arm_crypt32(), 1);
    assert_eq!(verdict("a3cac.playfabapi.com"), 0);
    assert_eq!(verdict("playfabapi.com"), 0);
    // Unity Gaming Services' hosts (ugs/) ride the same certificate.
    assert_eq!(verdict("lobby.services.api.unity.com"), 0);
    assert_eq!(verdict("player-auth.services.api.unity.com"), 0);
    assert_eq!(verdict("wire.unity3d.com"), 0);
    assert_eq!(verdict("cloud-save.services.api.unity.com"), 0);
    assert_eq!(verdict("config.unity3d.com"), 0);
    // And Demonware's sign-in hosts (demonware/), one label under its names only.
    assert_eq!(verdict("title-pc-auth3.prod.demonware.net"), 0);
    assert_eq!(verdict("umbrella.demonware.net"), 0);
    assert_eq!(
        verdict("stun.us.demonware.net"),
        0x800B_010F,
        "CERT_E_CN_NO_MATCH"
    );
    // Gearbox SHiFT's service hosts (shift/), and not the user-facing web portal.
    assert_eq!(verdict("discovery.services.gearboxsoftware.com"), 0);
    assert_eq!(verdict("account.services.gearboxsoftware.com"), 0);
    assert_eq!(
        verdict("shift.gearboxsoftware.com"),
        0x800B_010F,
        "CERT_E_CN_NO_MATCH"
    );
    // So do the Xbox Live friends hosts (xboxlive/), and no other Xbox Live host.
    assert_eq!(verdict("social.xboxlive.com"), 0);
    assert_eq!(verdict("profile.xboxlive.com"), 0);
    assert_eq!(verdict("userpresence.xboxlive.com"), 0);
    assert_eq!(verdict("privacy.xboxlive.com"), 0);
    assert_eq!(
        verdict("achievements.xboxlive.com"),
        0x800B_010F,
        "CERT_E_CN_NO_MATCH"
    );
    assert_eq!(
        verdict("www.example.com"),
        0x800B_010F,
        "CERT_E_CN_NO_MATCH"
    );

    // The client side refuses our server's certificate even now that the chain hook
    // trusts it here: Schannel's own check doesn't go through the hook (an untrusted
    // root), and past it ours refuses PeerParty's certificate. A redirected lookup
    // must not have PeerParty talk to itself (xboxlive/real.rs).
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let (s, _) = l.accept().unwrap();
        let _ = TlsStream::accept(s);
    });
    let e = TlsStream::connect(
        TcpStream::connect(("127.0.0.1", port)).unwrap(),
        "privacy.xboxlive.com",
    )
    .err()
    .expect("refused");
    assert!(
        e.to_string().contains("PeerParty's own") || e.to_string().contains("0x80090325"),
        "{e}"
    );
    let _ = server.join();

    // Unity's TLS reads the ROOT store and checks the chain itself: once armed, the
    // ROOT store this process opens lists our certificate; other stores don't, and
    // Windows' own ROOT store (opened through the original function) doesn't either.
    assert!(note_open_store(&table.code));
    let count_ours = |store: *mut core::ffi::c_void| {
        let (mut n, mut ours, mut prev) = (0, 0, ptr::null_mut::<CERT_CONTEXT>());
        loop {
            // SAFETY: `store` is a valid open cert store handle and `prev` is null or prior result.
            prev = unsafe { CertEnumCertificatesInStore(store, prev) };
            if prev.is_null() {
                break;
            }
            n += 1;
            if is_ours(prev).is_some() {
                ours += 1;
            }
        }
        // SAFETY: `store` is closed exactly once after enumeration completes.
        unsafe { CertCloseStore(store, 0) };
        (n, ours)
    };
    let open = |name: &str, provider: usize| {
        let w = wide(name);
        let a = format!("{name}\0");
        let para = if provider == CERT_STORE_PROV_SYSTEM_A {
            a.as_ptr() as *const _
        } else {
            w.as_ptr() as *const _
        };
        // CERT_SYSTEM_STORE_CURRENT_USER | CERT_STORE_READONLY_FLAG, as a reader would.
        // SAFETY: `para` points to a NUL-terminated store name matching `provider`.
        let s = unsafe { CertOpenStore(provider as _, 0, 0, 0x0001_0000 | 0x8000, para) };
        assert!(!s.is_null(), "{name}: {}", io::Error::last_os_error());
        s
    };
    let (before, none) = count_ours(open("ROOT", CERT_STORE_PROV_SYSTEM_W));
    assert_eq!(none, 0, "not listed before arming");
    assert_eq!(arm_root_store(), 1);
    assert_eq!(arm_root_store(), 1, "arming twice is harmless");
    // Only PeerParty's single session Root CA is listed in ROOT.
    let expected_ours = 1;
    let (after, ours) = count_ours(open("ROOT", CERT_STORE_PROV_SYSTEM_W));
    assert_eq!((after, ours), (before + expected_ours, expected_ours));
    assert_eq!(
        count_ours(open("root", CERT_STORE_PROV_SYSTEM_A)).1,
        expected_ours,
        "ANSI name, any case"
    );
    assert_eq!(
        count_ours(open("MY", CERT_STORE_PROV_SYSTEM_W)).1,
        0,
        "other stores untouched"
    );
    assert_eq!(count_ours(open("CA", CERT_STORE_PROV_SYSTEM_W)).1, 0);
    // (Its physical stores open through the detour too, so as crypt32's own nested opens.)
    // SAFETY: `STATE.open_store` holds the original `CertOpenStore` detour and `w` is NUL-terminated.
    let real = unsafe {
        let w = wide("ROOT");
        MAKING.with(|m| m.set(true));
        let s = STATE.open_store.get().unwrap().call(
            CERT_STORE_PROV_SYSTEM_W as _,
            0,
            0,
            0x0001_0000 | 0x8000,
            w.as_ptr() as *const _,
        );
        MAKING.with(|m| m.set(false));
        s
    };
    assert_eq!(
        count_ours(real),
        (before, 0),
        "Windows' ROOT store itself is unchanged"
    );
    assert!(opens_root(
        c"System".as_ptr().cast(),
        0x0001_0000,
        wide("Root").as_ptr() as *const _
    ));
    assert!(!opens_root(
        c"System".as_ptr().cast(),
        0x0001_0000,
        wide("ROOTS").as_ptr() as *const _
    ));
    assert!(!opens_root(CERT_STORE_PROV_MEMORY as _, 0, ptr::null()));
    assert!(!opens_root(
        c"File".as_ptr().cast(),
        0,
        ptr::without_provenance(0x100)
    ));
    assert!(!opens_root(
        c"Reg".as_ptr().cast(),
        0,
        ptr::without_provenance(0x8000_0001)
    ));
    assert!(!opens_root(
        c"Filename_A".as_ptr().cast(),
        0,
        c"ROOT".as_ptr().cast()
    ));
}

#[test]
fn concurrent_make_cert_shares_one_keypair() {
    let ca = root_ca().expect("session Root CA");
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
    let threads: Vec<_> = (0..4)
        .map(|i| {
            let barrier = std::sync::Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                let host = format!("concurrent-{i}.example.test");
                let cert =
                    make_leaf_cert(ca, &host, std::slice::from_ref(&host)).expect("leaf cert");
                assert!(!cert.encoded.is_empty());
                public_key_info(&cert).expect("public key info")
            })
        })
        .collect();
    let keys: Vec<Vec<u8>> = threads
        .into_iter()
        .map(|t| t.join().expect("worker thread"))
        .collect();
    assert!(!keys[0].is_empty());
    for key in &keys[1..] {
        assert_eq!(key, &keys[0], "concurrent init must use the same keypair");
    }
}

#[test]
fn cert_cache_refreshes_and_keeps_prior_certs_trusted() {
    let fake_cert = |tag: u8, engine: isize| {
        Arc::new(Cert {
            context: ptr::null_mut(),
            encoded: vec![tag; 8],
            engine,
            credentials: SecHandle {
                dwLower: 0,
                dwUpper: 0,
            },
        })
    };
    let mut cache = CertCache::new();
    assert!(cache.current_if_fresh(0).is_none());
    assert_eq!(cache.match_encoded(&[1; 8]), None);

    let c0 = fake_cert(1, 101);
    cache.store(0, Arc::clone(&c0));
    assert!(cache.current_if_fresh(0).is_some());
    assert!(cache.current_if_fresh(1).is_none());
    assert_eq!(cache.match_encoded(&[1; 8]), Some(101));

    let c1 = fake_cert(2, 202);
    cache.store(1, Arc::clone(&c1));
    assert!(cache.current_if_fresh(1).is_some());
    assert_eq!(cache.match_encoded(&[2; 8]), Some(202));
    // Prior cert remains trusted for in-flight connections.
    assert_eq!(cache.match_encoded(&[1; 8]), Some(101));

    let c_sni = fake_cert(3, 101);
    cache.store_host("nk.probed.test".into(), Arc::clone(&c_sni));
    assert_eq!(cache.match_encoded(&[3; 8]), Some(101));
    assert_eq!(cache.match_encoded(&[4; 8]), None);

    // Exceeding MAX_DYNAMIC_CERTS evicts the oldest entry into `previous`
    // while keeping both the newly inserted and recently evicted certs trusted.
    for i in 0..MAX_DYNAMIC_CERTS {
        let c = fake_cert((10 + i) as u8, 101);
        cache.store_host(format!("host-{i:03}.example.test"), c);
    }
    assert_eq!(cache.by_host.len(), MAX_DYNAMIC_CERTS);
    assert_eq!(
        cache.match_encoded(&[(10 + MAX_DYNAMIC_CERTS - 1) as u8; 8]),
        Some(101)
    );
    assert!(cache.previous.len() <= MAX_DYNAMIC_CERTS);

    // Filling `previous` past MAX_DYNAMIC_CERTS evicts the oldest entry FIFO.
    let mut prev_cache = CertCache::new();
    for i in 0..(MAX_DYNAMIC_CERTS + 1) {
        prev_cache.push_previous(fake_cert((100 + i) as u8, 303));
    }
    assert_eq!(prev_cache.previous.len(), MAX_DYNAMIC_CERTS);
    assert_eq!(prev_cache.match_encoded(&[100u8; 8]), None);
    assert_eq!(prev_cache.match_encoded(&[101u8; 8]), Some(303));
    assert_eq!(
        prev_cache.match_encoded(&[(100 + MAX_DYNAMIC_CERTS) as u8; 8]),
        Some(303)
    );
}

#[test]
fn parses_tls_client_hello_sni_safely() {
    fn build_client_hello(sni: Option<&str>) -> Vec<u8> {
        let mut exts = Vec::new();
        if let Some(host) = sni {
            let h = host.as_bytes();
            let list_len = (3 + h.len()) as u16;
            let ext_len = (2 + list_len as usize) as u16;
            exts.extend_from_slice(&0x0000u16.to_be_bytes());
            exts.extend_from_slice(&ext_len.to_be_bytes());
            exts.extend_from_slice(&list_len.to_be_bytes());
            exts.push(0x00); // host_name
            exts.extend_from_slice(&(h.len() as u16).to_be_bytes());
            exts.extend_from_slice(h);
        }
        let mut body = Vec::new();
        body.extend_from_slice(&[0x03, 0x03]); // TLS 1.2
        body.extend_from_slice(&[0xAA; 32]); // random
        body.push(0); // session_id len
        body.extend_from_slice(&2u16.to_be_bytes()); // cipher_suites len
        body.extend_from_slice(&[0x13, 0x01]);
        body.push(1); // compression len
        body.push(0);
        body.extend_from_slice(&(exts.len() as u16).to_be_bytes());
        body.extend_from_slice(&exts);

        let mut hs = Vec::new();
        hs.push(0x01); // ClientHello
        let blen = body.len();
        hs.push(((blen >> 16) & 0xFF) as u8);
        hs.push(((blen >> 8) & 0xFF) as u8);
        hs.push((blen & 0xFF) as u8);
        hs.extend_from_slice(&body);

        let mut rec = Vec::new();
        rec.push(0x16); // Handshake
        rec.extend_from_slice(&[0x03, 0x01]);
        rec.extend_from_slice(&(hs.len() as u16).to_be_bytes());
        rec.extend_from_slice(&hs);
        rec
    }

    let ch = build_client_hello(Some("NK.Offline-Probe.Test."));
    assert_eq!(
        parse_client_hello_sni(&ch),
        Some("nk.offline-probe.test".to_string())
    );
    assert_eq!(parse_client_hello_sni(&build_client_hello(None)), None);
    assert_eq!(parse_client_hello_sni(b"GET / HTTP/1.1\r\n"), None);
    assert_eq!(parse_client_hello_sni(&ch[..20]), None);
}

#[test]
fn dynamic_sni_leaf_cert_is_trusted_by_root_ca_chain_engine() {
    let leaf = cert_for_host("nk.offline-probe.test").expect("dynamic leaf cert");
    assert_eq!(is_ours(leaf.context), Some(leaf.engine));
    // SAFETY: `CERT_CHAIN_PARA` is a C struct where all-zero is a valid initial state.
    let mut para: CERT_CHAIN_PARA = unsafe { std::mem::zeroed() };
    para.cbSize = std::mem::size_of::<CERT_CHAIN_PARA>() as u32;
    let mut chain = ptr::null_mut();
    // SAFETY: `leaf.engine` and `leaf.context` are valid for the lifetime of `leaf`.
    let built = unsafe {
        CertGetCertificateChain(
            leaf.engine as _,
            leaf.context,
            ptr::null(),
            ptr::null_mut(),
            &para,
            0,
            ptr::null(),
            &mut chain,
        )
    };
    assert_ne!(built, 0, "{}", io::Error::last_os_error());
    let check_host = |host: &str| {
        let name = wide(host);
        let mut ssl = SslPolicy {
            size: std::mem::size_of::<SslPolicy>() as u32,
            auth_type: 2,
            checks: 0,
            server_name: name.as_ptr(),
        };
        let policy = CERT_CHAIN_POLICY_PARA {
            cbSize: std::mem::size_of::<CERT_CHAIN_POLICY_PARA>() as u32,
            dwFlags: 0,
            pvExtraPolicyPara: &mut ssl as *mut _ as *mut _,
        };
        // SAFETY: `CERT_CHAIN_POLICY_STATUS` is a C struct where all-zero is a valid initial state.
        let mut status: CERT_CHAIN_POLICY_STATUS = unsafe { std::mem::zeroed() };
        status.cbSize = std::mem::size_of::<CERT_CHAIN_POLICY_STATUS>() as u32;
        // SAFETY: `chain` was built successfully above; `policy` and `status` are valid stack pointers.
        let ok = unsafe { CertVerifyCertificateChainPolicy(4 as _, chain, &policy, &mut status) };
        assert_ne!(ok, 0);
        status.dwError
    };
    assert_eq!(check_host("nk.offline-probe.test"), 0);
    assert_eq!(check_host("other.example.test"), 0x800B_010F);
    // SAFETY: `chain` is freed exactly once here.
    unsafe { CertFreeCertificateChain(chain) };
}

#[test]
fn der_to_pem_wraps_at_64_chars_and_round_trips() {
    let der: Vec<u8> = (0..180u8).collect();
    let pem = der_to_pem(&der);
    assert!(pem.starts_with("-----BEGIN CERTIFICATE-----\n"));
    assert!(pem.ends_with("-----END CERTIFICATE-----\n"));
    let lines: Vec<&str> = pem.lines().collect();
    assert!(lines[1..lines.len() - 1].iter().all(|l| l.len() <= 64));
    let body: String = lines[1..lines.len() - 1].concat();
    let decoded = crate::util::encoding::base64_decode(&body).expect("valid base64");
    assert_eq!(decoded, der);
}

#[test]
fn build_ca_bundle_pem_deduplicates_and_merges_existing() {
    let root_a = vec![1u8; 40];
    let root_b = vec![2u8; 40];
    let session = vec![3u8; 40];

    let (pem, count) = build_ca_bundle_pem(
        &[root_a.clone(), root_a.clone(), root_b.clone()],
        &session,
        None,
    );
    assert_eq!(count, 3);
    assert_eq!(pem.matches("-----BEGIN CERTIFICATE-----").count(), 3);
    assert!(pem.contains(der_to_pem(&session).trim()));

    // Merging into an existing bundle appends the session CA once.
    let existing = der_to_pem(&root_a);
    let (merged, merged_count) = build_ca_bundle_pem(&[], &session, Some(&existing));
    assert_eq!(merged_count, 2);
    assert!(merged.contains(der_to_pem(&root_a).trim()));
    assert!(merged.contains(der_to_pem(&session).trim()));

    // Merging again when session CA is already present does not duplicate it.
    let (idempotent, idempotent_count) = build_ca_bundle_pem(&[], &session, Some(&merged));
    assert_eq!(idempotent_count, 2);
    assert_eq!(idempotent.matches("-----BEGIN CERTIFICATE-----").count(), 2);
}

#[test]
fn root_ca_exports_pem_bundle_and_sets_env_vars() {
    let ca = root_ca().expect("session Root CA");
    let ssl = std::env::var("SSL_CERT_FILE").expect("SSL_CERT_FILE set");
    let curl = std::env::var("CURL_CA_BUNDLE").expect("CURL_CA_BUNDLE set");
    assert_eq!(ssl, curl);
    let contents = std::fs::read_to_string(&ssl).expect("CA bundle file readable");
    let expected_pem = der_to_pem(&ca.encoded);
    assert!(
        contents.contains(expected_pem.trim()),
        "exported CA bundle must include session Root CA"
    );
    assert!(
        contents.matches("-----BEGIN CERTIFICATE-----").count() >= 1,
        "exported CA bundle must contain at least the session Root CA"
    );
    let session_path = session_ca_pem_path().expect("session_ca_pem_path set");
    let session_str = session_path.to_str().expect("UTF-8 session CA path");
    let session_contents = std::fs::read_to_string(session_str).expect("session CA PEM readable");
    assert_eq!(session_contents.trim(), expected_pem.trim());
}

#[test]
fn root_ca_includes_critical_key_usage_extension() {
    let ca = root_ca().expect("session Root CA");
    // SAFETY: `ca.context` and its `pCertInfo` are valid for the lifetime of `ca`.
    let info = unsafe { &*(*ca.context).pCertInfo };
    // SAFETY: `info.rgExtension` has `info.cExtension` initialized entries.
    let exts = unsafe { std::slice::from_raw_parts(info.rgExtension, info.cExtension as usize) };
    let ku = exts
        .iter()
        .find(|e| {
            // SAFETY: `e.pszObjId` is a valid NUL-terminated ASCII OID string from crypt32.
            let oid = unsafe { std::ffi::CStr::from_ptr(e.pszObjId as *const std::ffi::c_char) };
            oid.to_str().ok() == Some("2.5.29.15")
        })
        .expect("Root CA must include KeyUsage (2.5.29.15) extension");
    assert_ne!(ku.fCritical, 0, "KeyUsage must be marked critical");
    // SAFETY: `ku.Value.pbData` is valid for `ku.Value.cbData` readable bytes.
    let val = unsafe { std::slice::from_raw_parts(ku.Value.pbData, ku.Value.cbData as usize) };
    assert_eq!(val, &[0x03, 0x02, 0x01, 0x06]);
}
