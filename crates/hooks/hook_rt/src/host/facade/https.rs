//! Local HTTPS server, pass-through client, and TLS inspection facade.

use std::net::Ipv4Addr;

use crate::host::traits::HttpsHost;

/// Re-exported HTTP request/response types for stand-in server handlers.
pub mod server {
    pub use crate::host::types::{HttpResponse, Request};
}

/// Learned service-hostname queries.
pub mod learn {
    use crate::host::traits::HttpsHost;

    /// Returns whether `host` has been dynamically learned for `service`.
    pub fn is_learned(service: &str, host: &str) -> bool {
        crate::host::host().is_some_and(|h| HttpsHost::is_learned_host(h, service, host))
    }
}

/// Spawns a named accept loop forwarding incoming connections to `handler`.
pub fn spawn_accept_loop(
    listener: std::net::TcpListener,
    accept_name: &'static str,
    conn_name: &'static str,
    handler: fn(std::net::TcpStream),
) -> bool {
    crate::host::host()
        .is_some_and(|h| HttpsHost::spawn_accept_loop(h, listener, accept_name, conn_name, handler))
}

/// Spawns an accept loop that auto-detects the protocol on each connection.
pub fn spawn_auto_listener(
    listener: std::net::TcpListener,
    accept_name: &'static str,
    conn_name: &'static str,
) -> bool {
    crate::host::host()
        .is_some_and(|h| HttpsHost::spawn_auto_listener(h, listener, accept_name, conn_name))
}

/// Outbound HTTPS pass-through client helpers.
pub mod client {
    use crate::host::traits::HttpsHost;
    pub use crate::host::types::Waits;
    use crate::host::types::{HostRpcError, Request};

    /// Forwards `req` upstream to `host` using the given timeouts.
    pub fn pass_on(
        host: &'static str,
        req: &Request,
        waits: Waits,
    ) -> Result<(u16, String), HostRpcError> {
        crate::host::host()
            .ok_or(HostRpcError::HostNotRegistered)
            .and_then(|h| HttpsHost::pass_on(h, host, req, waits))
    }
}

/// Server-side TLS and certificate helpers.
pub mod tls {
    use std::io;
    use std::net::TcpStream;

    #[cfg(windows)]
    use windows_sys::Win32::Security::Cryptography::CERT_CONTEXT;

    use crate::host::traits::HttpsHost;
    pub use crate::host::traits::TlsConn;

    /// Returns whether `context` is PeerParty's own local TLS certificate.
    #[cfg(windows)]
    pub fn is_peerparty(context: *const CERT_CONTEXT) -> bool {
        crate::host::host().is_some_and(|h| HttpsHost::tls_is_peerparty(h, context))
    }

    /// Performs a server-side TLS handshake on `stream`.
    pub fn accept(stream: TcpStream) -> io::Result<Box<dyn TlsConn>> {
        crate::host::host()
            .ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "host not registered"))
            .and_then(|h| HttpsHost::tls_accept(h, stream))
    }
}

/// Returns the local HTTPS server's loopback IPv4 address if running.
pub fn server() -> Option<Ipv4Addr> {
    crate::host::host().and_then(HttpsHost::server)
}

/// Returns whether the local HTTPS server is currently serving.
pub fn serving() -> bool {
    crate::host::host().is_some_and(HttpsHost::serving)
}

/// Returns whether Schannel interception is active.
pub fn schannel_active() -> bool {
    crate::host::host().is_some_and(HttpsHost::schannel_active)
}

/// Returns whether `host` should be intercepted by Schannel hooks.
pub fn schannel_host(host: &str) -> bool {
    crate::host::host().is_some_and(|h| HttpsHost::schannel_host(h, host))
}
