//! "Agora", Ubisoft's own layer over Demonware (no relation to the Agora RTC voice SDK), which
//! games of around 2010 find their online matches with. gameconnect.rs gives the game the
//! address of its two TCP servers, here on this copy's loopback address:
//!
//! - auth.rs: Ubisoft's own sign-in, which hands out a Demonware ticket (port 3081);
//! - lobby.rs: Demonware's lobby service, of which the game uses matchmaking and the
//!   leaderboards (port 3105). sessions.rs keeps the matches and shares them with the players.
//!
//! The formats were read in what a game sends and in how it reads the answers.

mod auth;
pub(crate) mod bits;
mod crypto;
mod lobby;
pub(crate) mod sessions;

#[cfg(test)]
mod tests;

use std::hash::{BuildHasher, RandomState};
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream};
use std::sync::OnceLock;

pub use auth::is_our_certificate;
pub(in crate::ubisoft) use sessions::invited;

pub(super) const AUTH_PORT: u16 = 3081;
pub(super) const LOBBY_PORT: u16 = 3105;
/// The Demonware title id given to the game, which its ticket repeats.
pub(super) const TITLE: u32 = 0xA004;
/// More than the game ever sends at once; it takes no more itself.
const MAX_MESSAGE: usize = 0xFFF5;

/// Starts both servers once, on this copy's own address `ip`.
pub(super) fn ensure(ip: Ipv4Addr) {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        start(ip, AUTH_PORT, "auth", auth::serve);
        start(ip, LOBBY_PORT, "lobby", lobby::serve);
    });
}

fn start(ip: Ipv4Addr, port: u16, what: &'static str, serve: fn(TcpStream)) {
    let listener = match TcpListener::bind(SocketAddrV4::new(ip, port)) {
        Ok(l) => l,
        Err(e) => {
            crate::log!("ubisoft agora {what} could not listen on {ip}:{port}: {e}");
            return;
        }
    };
    let accept = std::thread::Builder::new()
        .name(format!("peerparty-agora-{what}"))
        .spawn(move || {
            for conn in listener.incoming().flatten() {
                let _ = conn.set_nodelay(true);
                if traced() {
                    crate::log!("ubisoft agora {what}: the game connects");
                }
                let one = std::thread::Builder::new().name(format!("peerparty-agora-{what}-conn"));
                if let Err(e) = one.spawn(move || serve(conn)) {
                    crate::log!("ubisoft agora {what} thread spawn failed: {e}");
                }
            }
        });
    if let Err(e) = accept {
        crate::log!("ubisoft agora {what} thread spawn failed: {e}");
        return;
    }
    peerparty_core::own::tcp(port).forever();
    crate::log!("ubisoft agora {what} on {ip}:{port}");
}

/// The player's Demonware id.
fn my_id() -> u64 {
    crate::net::lan_if_started().map_or(1, |lan| {
        let id = lan.me().0;
        u64::from_le_bytes(std::array::from_fn(|i| id[i])).max(1)
    })
}

fn random<const N: usize>() -> [u8; N] {
    let mut out = [0; N];
    for (i, part) in out.chunks_mut(8).enumerate() {
        let r = RandomState::new().hash_one(i).to_le_bytes();
        part.copy_from_slice(&r[..part.len()]);
    }
    out
}

fn hex(data: &[u8]) -> String {
    data.iter().map(|b| format!("{b:02x}")).collect()
}

fn traced() -> bool {
    crate::config::HookConfig::global().log.ubisoft_trace
}
