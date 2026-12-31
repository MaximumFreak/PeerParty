//! Shared TCP accept-loop helper for GameSpy local stand-in servers.

use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream};
use std::sync::atomic::{AtomicU16, Ordering};

pub(crate) fn start_tcp_server(
    ip: Ipv4Addr,
    default_port: u16,
    port_slot: &AtomicU16,
    accept_name: &'static str,
    conn_name: &'static str,
    handler: fn(TcpStream),
    label: &str,
) {
    if let Ok(listener) = TcpListener::bind(SocketAddrV4::new(ip, default_port))
        .or_else(|_| TcpListener::bind(SocketAddrV4::new(ip, 0)))
    {
        let port = listener.local_addr().map_or(default_port, |a| a.port());
        if crate::https::spawn_accept_loop(listener, accept_name, conn_name, handler) {
            port_slot.store(port, Ordering::Relaxed);
            peerparty_core::own::tcp(port).forever();
            crate::log!("gamespy {label} on {ip}:{port}");
        }
    }
}
