//! Callback sink trait and borrowed datagram batch item for `mesh`.

use std::sync::Arc;

use super::conn::Conn;
use crate::id::PeerId;
use crate::wire::Msg;

/// One borrowed `Msg::ChanData` datagram queued for batched delivery to [`Sink::chan_data_batch`].
pub(crate) struct ChanDataItem<'a> {
    pub(crate) conn: Arc<Conn>,
    pub(crate) socket: &'a str,
    pub(crate) channel: u8,
    pub(crate) reliable: bool,
    pub(crate) data: &'a [u8],
}

pub(crate) trait Sink: Send + Sync + 'static {
    /// A handshaken connection. Returns false when we already have a better one: the
    /// new one is then retired, not cut, so what the peer already sent on it arrives.
    fn connected(&self, conn: &Arc<Conn>, name: String) -> bool;
    /// `ordered` is true for a frame off the TCP stream, false for a datagram.
    fn message(&self, conn: &Arc<Conn>, msg: Msg, ordered: bool);
    /// Borrowed fast path for unreliable `Msg::ChanData` datagrams.
    fn chan_data(&self, conn: &Arc<Conn>, socket: &str, channel: u8, reliable: bool, data: &[u8]) {
        self.message(
            conn,
            Msg::ChanData {
                socket: socket.into(),
                channel,
                reliable,
                data: data.to_vec(),
            },
            false,
        );
    }
    /// Batched borrowed fast path for unreliable `Msg::ChanData` datagrams.
    fn chan_data_batch(&self, items: &[ChanDataItem<'_>]) {
        for item in items {
            self.chan_data(
                &item.conn,
                item.socket,
                item.channel,
                item.reliable,
                item.data,
            );
        }
    }
    fn disconnected(&self, conn: &Arc<Conn>);
    fn knows(&self, peer: PeerId) -> bool;
    /// Known, but only through an internet tunnel: a LAN connection would replace it.
    fn upgradable(&self, peer: PeerId) -> bool;
    /// True when `addr` is a registered private-room connection (direct or relayed)
    /// whose peer may advertise a different derived `game` key.
    fn is_room_addr(&self, _addr: std::net::SocketAddr) -> bool {
        false
    }
    /// The live connection to a peer.
    fn conn(&self, peer: PeerId) -> Option<Arc<Conn>>;
    /// A copy of our game that speaks another wire version (an older or newer PeerParty)
    /// was heard: the two can't connect, and the player should know why.
    fn other_version(&self, id: PeerId, version: u16);
    fn log(&self, line: &str);
}
