pub(crate) use peerparty_hook_photon::{gave, in_use, is_server_target, local_room, room_view};

#[cfg(test)]
pub(crate) use peerparty_hook_photon::{enet, fusion, gp16, gp18, message, value, ws};

/// Lookups of Photon Cloud's hosts go to the LAN's Photon servers.
pub(crate) static DNS: crate::service_types::DnsService = crate::service_types::DnsService {
    layer: "photon",
    is_host: peerparty_hook_photon::is_photon_host,
    redirect: peerparty_hook_photon::redirect,
};

pub(crate) mod wss {
    pub(crate) use peerparty_hook_photon::wss::tcp_target;

    /// Photon's hosts on the local HTTPS server.
    pub(crate) static HTTPS: crate::service_types::HttpsService =
        crate::service_types::HttpsService {
            name: "photon",
            cert_names: peerparty_hook_photon::wss::cert_names,
            is_host: peerparty_hook_photon::wss::is_wss_host,
            // Only WebSockets are served; Photon's servers answer no plain requests.
            handle: |_| crate::service_types::HttpResponse::json(404, "{}"),
            upgrade: Some(serve),
            plain_upgrade: Some(serve_plain),
            // UnityTls may read the ROOT store before the first connection comes here.
            reads_root_early: peerparty_hook_photon::wss::reads_root_early,
        };

    impl peerparty_hook_photon::wss::SpliceStream for Box<dyn crate::service_types::WsTlsStream> {
        fn socket(&self) -> &std::net::TcpStream {
            crate::service_types::WsTlsStream::socket(self.as_ref())
        }

        fn set_nonblocking(&mut self, nonblocking: bool) -> std::io::Result<()> {
            crate::service_types::WsTlsStream::set_nonblocking(self.as_mut(), nonblocking)
        }

        fn has_buffered_read(&self) -> bool {
            crate::service_types::WsTlsStream::has_buffered_read(self.as_ref())
        }

        fn wants_write(&self) -> bool {
            crate::service_types::WsTlsStream::wants_write(self.as_ref())
        }

        fn flush_write(&mut self) -> std::io::Result<()> {
            crate::service_types::WsTlsStream::flush_write(self.as_mut())
        }
    }

    fn serve(
        mut tls: Box<dyn crate::service_types::WsTlsStream>,
        req: &crate::service_types::Request,
        pending: Vec<u8>,
    ) {
        if let Some(up) = peerparty_hook_photon::wss::connect_upstream(
            req.header("Host"),
            &req.method,
            &req.path,
            &req.headers,
            &req.body,
            &pending,
            true,
        ) {
            peerparty_hook_photon::wss::splice(&mut tls, up);
        }
    }

    pub(crate) fn serve_plain(
        mut conn: std::net::TcpStream,
        req: &crate::service_types::Request,
        pending: Vec<u8>,
    ) {
        if let Some(up) = peerparty_hook_photon::wss::connect_upstream(
            req.header("Host"),
            &req.method,
            &req.path,
            &req.headers,
            &req.body,
            &pending,
            false,
        ) {
            peerparty_hook_photon::wss::splice(&mut conn, up);
        }
    }
}
