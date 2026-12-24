//! Declarative glue for thin HTTP/DNS/WebSocket SDK adapter modules.

/// Defines `pub(crate) static HTTPS` and `pub(crate) static DNS` (plus optional WebSocket upgrade
/// handlers and optional `pub(crate) static SCHANNEL`) for a thin SDK adapter shim.
macro_rules! https_dns_service {
    (
        name: $name:expr,
        cert_names: $cert_names:expr,
        is_host: $is_host:expr,
        handle: $handle:expr,
        reads_root_early: $reads_root_early:expr,
        redirect: $redirect:expr $(,
        upgrade: $upgrade:expr)? $(,
        plain_upgrade: $plain_upgrade:expr)? $(,
        schannel: {
            active_or_wanted: $active_or_wanted:expr,
            is_active_host: $is_active_host:expr $(,)?
        })? $(,)?
    ) => {
        /// Local HTTPS/HTTP service registration for this SDK layer.
        pub(crate) static HTTPS: $crate::https::HttpsService = $crate::https::HttpsService {
            name: $name,
            cert_names: $cert_names,
            is_host: $is_host,
            handle: $handle,
            upgrade: $crate::sdk_shim::https_dns_service!(@opt $($upgrade)?),
            plain_upgrade: $crate::sdk_shim::https_dns_service!(@opt $($plain_upgrade)?),
            reads_root_early: $reads_root_early,
        };

        /// DNS redirection registration for this SDK layer.
        pub(crate) static DNS: $crate::net::dns::DnsService = $crate::net::dns::DnsService {
            layer: $name,
            is_host: $is_host,
            redirect: $redirect,
        };

        $(
            /// Windows SChannel TLS registration for this SDK layer.
            pub(crate) static SCHANNEL: $crate::https::SchannelService = $crate::https::SchannelService {
                name: $name,
                active_or_wanted: $active_or_wanted,
                is_active_host: $is_active_host,
            };
        )?
    };
    (@opt) => { None };
    (@opt $v:expr) => { Some($v) };
}
pub(crate) use https_dns_service;

/// Builds a TLS WebSocket upgrade adapter that sets the stream read timeout to
/// `$poll` before delegating to `$serve`.
macro_rules! tls_ws_poll {
    ($poll:expr, $serve:path) => {
        |tls: $crate::https::tls::TlsStream, req: &$crate::https::Request, pending: Vec<u8>| {
            let _ = tls.set_read_timeout(Some($poll));
            $serve(tls, req, pending);
        }
    };
}
pub(crate) use tls_ws_poll;

/// Builds a TLS WebSocket upgrade adapter for stand-ins whose `serve_stream` accepts
/// a `Fn(&mut S, Option<Duration>)` read-timeout setter.
macro_rules! tls_ws_opt_timeout {
    ($serve:path) => {
        |tls: $crate::https::tls::TlsStream, req: &$crate::https::Request, pending: Vec<u8>| {
            $serve(tls, req, pending, |s, d| {
                let _ = s.set_read_timeout(d);
            });
        }
    };
}
pub(crate) use tls_ws_opt_timeout;

/// Builds a TLS WebSocket upgrade adapter for stand-ins whose `serve_stream` accepts
/// a `Fn(&mut S, Duration)` read-timeout setter.
macro_rules! tls_ws_timeout {
    ($serve:path) => {
        |tls: $crate::https::tls::TlsStream, req: &$crate::https::Request, pending: Vec<u8>| {
            $serve(tls, req, pending, |s, d| {
                let _ = s.set_read_timeout(Some(d));
            });
        }
    };
}
pub(crate) use tls_ws_timeout;
