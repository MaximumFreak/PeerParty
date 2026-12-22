pub use peerparty_hook_demonware::{active, auth, is_host, mm, schannel, storage};

#[cfg(test)]
pub use peerparty_hook_demonware::{crypto, lobby, set_active, stun};

/// Demonware's sign-in hosts on the local HTTPS server.
pub static HTTPS: crate::https::HttpsService = crate::https::HttpsService {
    name: "demonware",
    cert_names: || vec!["*.prod.demonware.net", "*.demonware.net"],
    is_host: peerparty_hook_demonware::is_host,
    handle: |req| handle(req).into(),
    upgrade: None,
    plain_upgrade: None,
    reads_root_early: || false,
};

/// Demonware uses Windows SChannel (via `sspicli`) for TLS.
pub static SCHANNEL: crate::https::SchannelService = crate::https::SchannelService {
    name: "demonware",
    active_or_wanted: || active() || peerparty_hook_demonware::wanted(),
    is_active_host: |h| active() && is_host(h),
};

/// Lookups of Demonware's hosts.
pub static DNS: crate::net::dns::DnsService = crate::net::dns::DnsService {
    layer: "demonware",
    is_host: peerparty_hook_demonware::is_host,
    redirect: peerparty_hook_demonware::redirect,
};

pub(crate) fn handle(req: &crate::https::Request) -> (u16, String) {
    peerparty_hook_demonware::auth::handle(req)
}

pub fn register_host() {
    crate::register_host_services();
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::Security::Authentication::Identity::{
        AcquireCredentialsHandleW, FreeCredentialsHandle, SCH_CRED_AUTO_CRED_VALIDATION,
        SCH_CRED_REVOCATION_CHECK_CHAIN, SCHANNEL_CRED, SCHANNEL_CRED_VERSION,
        SECPKG_CRED_OUTBOUND, UNISP_NAME_W,
    };
    use windows_sys::Win32::Security::Credentials::SecHandle;

    /// A client like libcurl's SChannel back end (automatic validation with a
    /// revocation check) reaches PeerParty's HTTPS server under a Demonware name, and
    /// still refuses it under any other name.
    #[test]
    fn a_curl_like_schannel_client_accepts_peerpartys_server_for_demonware_only() {
        use std::net::TcpStream;
        super::register_host();
        let ip = crate::https::server().expect("service started");
        let sspicli = crate::watch::modules()
            .into_iter()
            .find(|(_, n)| n.eq_ignore_ascii_case("sspicli.dll"))
            .expect("sspicli loaded");
        // SAFETY: `sspicli.0` is a loaded module base address from `watch::modules`.
        let table = unsafe { crate::sys::pe::exports(sspicli.0 as *const u8).unwrap() };
        assert_eq!(super::schannel::attach(&table.code), 6);
        super::set_active();
        let try_host = |host: &str| -> std::io::Result<()> {
            // SAFETY: `SCHANNEL_CRED` is a C struct where all-zero is a valid initial state.
            let mut sc: SCHANNEL_CRED = unsafe { std::mem::zeroed() };
            sc.dwVersion = SCHANNEL_CRED_VERSION;
            sc.dwFlags = SCH_CRED_AUTO_CRED_VALIDATION | SCH_CRED_REVOCATION_CHECK_CHAIN;
            let mut creds = SecHandle {
                dwLower: 0,
                dwUpper: 0,
            };
            // SAFETY: All pointers reference valid stack/static data for the duration of the call.
            let rc = unsafe {
                AcquireCredentialsHandleW(
                    std::ptr::null(),
                    UNISP_NAME_W,
                    SECPKG_CRED_OUTBOUND,
                    std::ptr::null(),
                    &sc as *const _ as *const _,
                    None,
                    std::ptr::null(),
                    &mut creds,
                    std::ptr::null_mut(),
                )
            };
            assert_eq!(rc, 0);
            let mut sock = TcpStream::connect((ip, 443))?;
            sock.set_read_timeout(Some(std::time::Duration::from_secs(10)))?;
            let target: Vec<u16> = host.encode_utf16().chain(Some(0)).collect();
            let mut ctx = SecHandle {
                dwLower: 0,
                dwUpper: 0,
            };
            let mut incoming = Vec::new();
            let r = crate::https::client::client_handshake(
                &mut sock,
                &creds,
                &target,
                &mut ctx,
                false,
                &mut incoming,
            );
            // SAFETY: `creds` was acquired successfully above and is freed once here.
            unsafe { FreeCredentialsHandle(&creds) };
            r
        };
        try_host("title-pc-auth3.prod.demonware.net").expect("handshake under a Demonware name");
        assert!(
            try_host("www.example.com").is_err(),
            "any other name keeps Windows' check"
        );
    }
}
