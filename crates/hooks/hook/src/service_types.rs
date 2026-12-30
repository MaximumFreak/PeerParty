//! Leaf service-descriptor types and invite protocol constants shared across
//! `crates/hooks/hook`. This module intentionally imports NO sibling modules
//! (`https`, `net`, `invite`, `overlay`, `ipc`, `watch`, `sys`, or SDK shims)
//! so thin SDK shims and runtime subsystems stay decoupled from one another.

use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use peerparty_core::{Lobby, PeerId};
pub use peerparty_hook_rt::host::net::Front;
pub use peerparty_hook_rt::util::http::{HttpResponse, Request};

/// What an invite to a game that joins by room code (Photon) carries: the code, for the
/// other player to type into their game (the overlay does it for them).
pub const CODE_PREFIX: &str = "peerparty:code:";

/// The connect string of a "please invite me" message (the overlay's Join button). A
/// copy that gets one invites the sender to where it is.
pub const JOIN_REQUEST: &str = "peerparty:join-request";

/// The answers to a Join request that sends no invite, back to the player who asked:
/// they're with us already, or we aren't anywhere to invite them to.
pub const JOIN_TOGETHER: &str = "peerparty:join-together";
pub const JOIN_NOWHERE: &str = "peerparty:join-nowhere";

/// A TLS stream handed to WebSocket upgrade handlers (implemented by `https::tls::TlsStream`).
pub trait WsTlsStream: Read + Write + Send {
    fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()>;
    fn socket(&self) -> &TcpStream;
    fn set_nonblocking(&mut self, nonblocking: bool) -> io::Result<()>;
    fn has_buffered_read(&self) -> bool;
    fn wants_write(&self) -> bool;
    fn flush_write(&mut self) -> io::Result<()>;
}

/// Callback that takes ownership of a TLS stream after a WebSocket upgrade.
pub type WsUpgradeFn = fn(Box<dyn WsTlsStream>, &Request, Vec<u8>);

/// A web service the local server answers for.
pub struct HttpsService {
    /// Its name, for the log (and its layer, `PEERPARTY_SKIP`).
    pub name: &'static str,
    /// The names its hosts' certificate must carry (`*.` covers one label).
    pub cert_names: fn() -> Vec<&'static str>,
    /// Whether a request's `Host` header (port and case as the game sent them) is one
    /// of this service's.
    pub is_host: fn(&str) -> bool,
    /// Answers a request with a typed HTTP response (status, content type, headers, body).
    pub handle: fn(&Request) -> HttpResponse,
    /// Takes the connection over for a WebSocket upgrade, for a service that has one:
    /// the stream, the request and the bytes read past it.
    pub upgrade: Option<WsUpgradeFn>,
    /// Takes a cleartext WebSocket upgrade connection over, for a service supporting `ws://`.
    pub plain_upgrade: Option<fn(TcpStream, &Request, Vec<u8>)>,
    /// Whether the game may check this service's certificate against the ROOT store it
    /// reads itself (UnityTls), before its first lookup comes here: then PeerParty's
    /// certificate is listed there from crypt32's load on.
    pub reads_root_early: fn() -> bool,
}

/// A service whose TLS connections may use Windows SChannel (bypassing crypt32's
/// `CertGetCertificateChain` check and requiring the `sspicli` SChannel hook).
pub struct SchannelService {
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "verified against hub::HTTPS and catalog::LAYERS in tests"
        )
    )]
    pub name: &'static str,
    pub active_or_wanted: fn() -> bool,
    pub is_active_host: fn(&str) -> bool,
}

/// A service whose hosts' lookups PeerParty answers (the table: hub/mod.rs `DNS`).
pub struct DnsService {
    /// Its layer (`PEERPARTY_SKIP`, catalog id): when it's turned off for this game, a
    /// lookup of its hosts is noted for the overlay.
    pub layer: &'static str,
    /// Whether a looked-up name (lowercase, no trailing dot) is one of its hosts.
    pub is_host: fn(&str) -> bool,
    /// Where a lookup of `host` goes instead, as an address's text; None leaves it
    /// alone (the service is off for this game, or isn't up).
    pub redirect: fn(&str) -> Option<String>,
}

/// An SDK whose lobbies and presence carry invites (the table: hub/mod.rs `INVITES`,
/// in the order their presence is offered).
pub struct InviteCarrier {
    pub front: Front,
    /// The LAN namespaces its lobbies are kept under.
    pub namespaces: &'static [&'static str],
    /// The lobby the game is in through this SDK, by the SDK's own account of it.
    pub current_lobby: fn() -> Option<Lobby>,
    /// Where a friend joining us through this SDK's presence should go.
    pub my_connect: fn() -> Option<String>,
    /// Whether `peer` plays with us in a session whose lobbies don't say so.
    pub in_our_session: fn(PeerId) -> bool,
    /// How strongly this SDK claims an invite that arrived, by its connect string and
    /// its lobby's namespace (`taker` picks one SDK).
    pub accept_invite: fn(&str, Option<&str>) -> Claim,
    /// The join requests its SDK sends as invites (EOS's custom invites), if it has any.
    pub join_requests: Option<JoinRequests>,
    /// Why the game may have nothing to invite to, for the log (when the game uses it).
    pub diagnosis: fn() -> Option<String>,
}

/// An SDK's "please let me join you", which travels as an invite.
pub struct JoinRequests {
    /// Whether a connect string is a request to join us.
    pub is_request: fn(&str) -> bool,
    /// Whether it's the answer to our own request: a reply, nothing to answer.
    pub is_reply: fn(&str) -> bool,
    /// The player said no to `from`'s request.
    pub decline: fn(PeerId),
}

/// How strongly a carrier claims an invite, weakest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Claim {
    No,
    /// It can take it when no one else will.
    Fallback,
    /// It takes it (the first such carrier in the table wins).
    Takes,
    /// It's this SDK's alone, when the game uses that SDK.
    SoleWhenUsed,
    /// It's this SDK's alone, whatever the game uses (no other SDK can read it).
    Sole,
    /// The same, and only the game itself can accept it: it asks the player, not the overlay.
    InGame,
}

/// An SDK whose game hears PeerParty's overlay as its own (the table: hub/mod.rs
/// `OVERLAY`): Steam's `GameOverlayActivated_t`, EOS's display settings, Galaxy's
/// overlay visibility listener.
pub struct OverlayListener {
    /// The overlay opened (true) or closed.
    pub on_overlay_visible: fn(bool),
}
