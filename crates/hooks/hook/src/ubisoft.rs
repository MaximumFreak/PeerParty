mod agora_trust;

pub(crate) use peerparty_hook_ubisoft::{NS, handle, is_host, wanted};

#[cfg(test)]
pub(crate) use peerparty_hook_ubisoft::{fuzz_shared_matches, prudp, quazal, rmc, storm};

crate::sdk_shim::https_dns_service! {
    name: "ubisoft",
    cert_names: peerparty_hook_ubisoft::cert_names,
    is_host: is_host,
    handle: |req| handle(req).into(),
    reads_root_early: wanted,
    redirect: redirect,
    upgrade: crate::sdk_shim::tls_ws!(peerparty_hook_ubisoft::storm::serve_ws),
    schannel: {
        active_or_wanted: wanted,
        is_active_host: |h| wanted() && is_host(h),
    },
}

/// Where a host of Ubisoft's goes, once the game takes PeerParty's sign-in for it.
pub(crate) fn redirect(host: &str) -> Option<String> {
    let to = peerparty_hook_ubisoft::redirect(host)?;
    if host.eq_ignore_ascii_case("gconnect.ubi.com") {
        agora_trust::arm();
    }
    Some(to)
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
