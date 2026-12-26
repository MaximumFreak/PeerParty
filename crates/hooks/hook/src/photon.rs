pub(crate) use peerparty_hook_photon::{gave, in_use, is_server_target, local_room, room_view};

#[cfg(test)]
pub(crate) use peerparty_hook_photon::{enet, fusion, gp16, gp18, message, value, ws};

/// Lookups of Photon Cloud's hosts go to the LAN's Photon servers.
pub(crate) static DNS: crate::net::dns::DnsService = crate::net::dns::DnsService {
    layer: "photon",
    is_host: peerparty_hook_photon::is_photon_host,
    redirect: peerparty_hook_photon::redirect,
};

pub(crate) mod wss {
    pub(crate) use peerparty_hook_photon::wss::*;

    /// Photon's hosts on the local HTTPS server.
    pub(crate) static HTTPS: crate::https::HttpsService = crate::https::HttpsService {
        name: "photon",
        cert_names: peerparty_hook_photon::wss::cert_names,
        is_host: peerparty_hook_photon::wss::is_wss_host,
        // Only WebSockets are served; Photon's servers answer no plain requests.
        handle: |_| crate::https::HttpResponse::json(404, "{}"),
        upgrade: Some(serve),
        plain_upgrade: Some(serve_plain),
        // UnityTls may read the ROOT store before the first connection comes here.
        reads_root_early: peerparty_hook_photon::wss::reads_root_early,
    };

    impl peerparty_hook_photon::wss::SpliceStream for crate::https::tls::TlsStream {
        fn socket(&self) -> &std::net::TcpStream {
            crate::https::tls::TlsStream::socket(self)
        }

        fn set_nonblocking(&mut self, nonblocking: bool) -> std::io::Result<()> {
            crate::https::tls::TlsStream::set_nonblocking(self, nonblocking)
        }

        fn has_buffered_read(&self) -> bool {
            crate::https::tls::TlsStream::has_buffered_read(self)
        }

        fn wants_write(&self) -> bool {
            crate::https::tls::TlsStream::wants_write(self)
        }

        fn flush_write(&mut self) -> std::io::Result<()> {
            crate::https::tls::TlsStream::flush_outgoing(self)
        }
    }

    fn serve(mut tls: crate::https::tls::TlsStream, req: &crate::https::Request, pending: Vec<u8>) {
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
        req: &crate::https::Request,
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

/// Wires the host `hook` crate's callbacks into `peerparty_hook_rt::host`.
pub(crate) use crate::register_host_services as register_host;
