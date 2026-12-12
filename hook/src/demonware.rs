pub use peerparty_hook_demonware::{active, auth, mm, schannel, storage, wanted};

#[cfg(test)]
pub use peerparty_hook_demonware::{crypto, is_host, lobby, set_active, stun};

/// Demonware's sign-in hosts on the local HTTPS server.
pub static HTTPS: crate::https::HttpsService = crate::https::HttpsService {
    name: "demonware",
    cert_names: || vec!["*.prod.demonware.net", "*.demonware.net"],
    is_host: peerparty_hook_demonware::is_host,
    handle,
    upgrade: None,
    reads_root_early: || false,
};

/// Lookups of Demonware's hosts.
pub static DNS: crate::net::dns::DnsService = crate::net::dns::DnsService {
    layer: "demonware",
    is_host: peerparty_hook_demonware::is_host,
    redirect: peerparty_hook_demonware::redirect,
};

pub(crate) fn handle(req: &crate::https::Request) -> (u16, String) {
    let r = peerparty_hook_demonware::Request {
        method: req.method.clone(),
        path: req.path.clone(),
        headers: req.headers.clone(),
        body: req.body.clone(),
    };
    peerparty_hook_demonware::auth::handle(&r)
}

pub fn register_host() {
    peerparty_hook_demonware::set_host(peerparty_hook_demonware::DemonwareHost {
        config_modes_official: crate::config::modes::official,
        hub_my_steam_id: crate::hub::accounts::my_steam_id,
        https_server: crate::https::server,
        net_enabled: crate::net::enabled,
        net_skip: crate::net::skip,
        net_lan: crate::net::lan,
        net_lan_if_started: crate::net::lan_if_started,
        net_set_presence: crate::net::set_presence,
    });
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::Security::Authentication::Identity::{
        AcquireCredentialsHandleW, FreeCredentialsHandle, SCHANNEL_CRED, SCHANNEL_CRED_VERSION,
        SCH_CRED_AUTO_CRED_VALIDATION, SCH_CRED_REVOCATION_CHECK_CHAIN, SECPKG_CRED_OUTBOUND,
        UNISP_NAME_W,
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
        let table = unsafe { crate::sys::pe::exports(sspicli.0 as *const u8).unwrap() };
        assert_eq!(super::schannel::attach(&table.code), 6);
        super::set_active();
        let try_host = |host: &str| -> std::io::Result<()> {
            let mut sc: SCHANNEL_CRED = unsafe { std::mem::zeroed() };
            sc.dwVersion = SCHANNEL_CRED_VERSION;
            sc.dwFlags = SCH_CRED_AUTO_CRED_VALIDATION | SCH_CRED_REVOCATION_CHECK_CHAIN;
            let mut creds = SecHandle { dwLower: 0, dwUpper: 0 };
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
            let mut ctx = SecHandle { dwLower: 0, dwUpper: 0 };
            let mut incoming = Vec::new();
            let r = crate::https::client::client_handshake(&mut sock, &creds, &target, &mut ctx, false, &mut incoming);
            unsafe { FreeCredentialsHandle(&creds) };
            r
        };
        try_host("title-pc-auth3.prod.demonware.net").expect("handshake under a Demonware name");
        assert!(try_host("www.example.com").is_err(), "any other name keeps Windows' check");
    }
}
