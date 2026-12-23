mod agora_trust;

pub use peerparty_hook_ubisoft::{NS, handle, is_host, wanted};

#[cfg(test)]
pub use peerparty_hook_ubisoft::{prudp, quazal, rmc, storm};

/// Ubisoft Connect Services & Storm HTTP/HTTPS/WSS endpoints on PeerParty's local server.
pub static HTTPS: crate::https::HttpsService = crate::https::HttpsService {
    name: "ubisoft",
    cert_names: peerparty_hook_ubisoft::cert_names,
    is_host,
    handle: |req| handle(req).into(),
    upgrade: Some(serve_tls),
    plain_upgrade: None,
    reads_root_early: wanted,
};

/// Ubisoft Connect uses Windows SChannel (via `sspicli`) for TLS.
pub static SCHANNEL: crate::https::SchannelService = crate::https::SchannelService {
    name: "ubisoft",
    active_or_wanted: wanted,
    is_active_host: |h| wanted() && is_host(h),
};

/// DNS redirection for Ubisoft Connect multiplayer, Quazal, and Storm hosts.
pub static DNS: crate::net::dns::DnsService = crate::net::dns::DnsService {
    layer: "ubisoft",
    is_host,
    redirect,
};

/// Where a host of Ubisoft's goes, once the game takes PeerParty's sign-in for it.
pub fn redirect(host: &str) -> Option<String> {
    let to = peerparty_hook_ubisoft::redirect(host)?;
    if host.eq_ignore_ascii_case("gconnect.ubi.com") {
        agora_trust::arm();
    }
    Some(to)
}

fn serve_tls(tls: crate::https::tls::TlsStream, req: &crate::https::Request, leftover: Vec<u8>) {
    peerparty_hook_ubisoft::storm::serve_ws(tls, req, leftover, |s, d| {
        let _ = s.set_read_timeout(d);
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn schannel_service_is_registered_and_matches_wanted_hosts() {
        let entry = crate::hub::SCHANNEL
            .iter()
            .find(|s| s.name == "ubisoft")
            .expect("ubisoft SCHANNEL registered in hub::SCHANNEL");
        assert_eq!(entry.name, super::SCHANNEL.name);
        let wanted = super::wanted();
        assert_eq!((entry.active_or_wanted)(), wanted);
        assert_eq!((entry.is_active_host)("public-ubiservices.ubi.com"), wanted);
        assert!(!(entry.is_active_host)("www.example.com"));
        assert!(!(entry.is_active_host)("connect.ubisoft.com"));
        assert!(!(entry.is_active_host)("store.ubisoft.com"));
    }
}
