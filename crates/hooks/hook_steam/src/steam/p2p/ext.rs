use super::*;

/// Wire channel reserved for Steam `i32` P2P channels outside `0..=254`. Packets on this
/// channel carry a 4-byte little-endian `i32` channel prefix before the game payload so
/// arbitrary 32-bit channel numbers never truncate onto `0..=254` or collide with each other.
pub(super) const EXT_CHANNEL: u8 = 255;
pub(super) const MAX_EXT_PACKETS: usize = 512;
pub(super) const MAX_EXT_BYTES: usize = 4 * 1024 * 1024;
pub(super) const MAX_EXT_CHANNELS: usize = 64;
pub(super) const MAX_EXT_PEER_PACKETS: usize = 128;
pub(super) const MAX_EXT_PEER_BYTES: usize = 1024 * 1024;
pub(super) const MAX_EXT_PEER_CHANNELS: usize = 16;

pub(super) fn is_direct_channel(c: i32) -> bool {
    (0..EXT_CHANNEL as i32).contains(&c)
}

pub(super) fn encode_channel_packet(chan: i32, body: &[u8]) -> (u8, std::borrow::Cow<'_, [u8]>) {
    if is_direct_channel(chan) {
        return (chan as u8, std::borrow::Cow::Borrowed(body));
    }
    let mut framed = Vec::with_capacity(4 + body.len());
    framed.extend_from_slice(&chan.to_le_bytes());
    framed.extend_from_slice(body);
    (EXT_CHANNEL, std::borrow::Cow::Owned(framed))
}

pub(super) struct ExtPacket {
    pub(super) packet: peerparty_core::Packet,
    pub(super) header_len: usize,
}

impl ExtPacket {
    #[cfg(test)]
    pub(super) fn payload(&self) -> &[u8] {
        self.packet.data.get(self.header_len..).unwrap_or_default()
    }

    pub(super) fn payload_len(&self) -> usize {
        self.packet.data.len().saturating_sub(self.header_len)
    }
}

pub(super) fn decode_ext_packet(p: peerparty_core::Packet) -> Option<(i32, ExtPacket)> {
    let (&header, _) = p.data.split_first_chunk::<4>()?;
    let chan = i32::from_le_bytes(header);
    // Direct channels ride their own wire channel and are never read from EXT_INBOX.
    if is_direct_channel(chan) {
        return None;
    }
    Some((
        chan,
        ExtPacket {
            packet: p,
            header_len: 4,
        },
    ))
}

#[derive(Default)]
pub(super) struct PeerExtUsage {
    pub(super) packets: usize,
    pub(super) bytes: usize,
    pub(super) channels: std::collections::HashMap<(bool, i32), usize>,
}

#[derive(Default)]
pub(super) struct ExtInbox {
    pub(super) queues:
        std::collections::HashMap<(bool, i32), std::collections::VecDeque<ExtPacket>>,
    pub(super) peers: std::collections::HashMap<peerparty_core::PeerId, PeerExtUsage>,
    pub(super) total_packets: usize,
    pub(super) total_bytes: usize,
}

fn account_removed(
    peers: &mut std::collections::HashMap<peerparty_core::PeerId, PeerExtUsage>,
    total_packets: &mut usize,
    total_bytes: &mut usize,
    key: (bool, i32),
    peer: peerparty_core::PeerId,
    len: usize,
) {
    *total_packets = total_packets.saturating_sub(1);
    *total_bytes = total_bytes.saturating_sub(len);
    if let Some(usage) = peers.get_mut(&peer) {
        usage.packets = usage.packets.saturating_sub(1);
        usage.bytes = usage.bytes.saturating_sub(len);
        if let Some(c) = usage.channels.get_mut(&key) {
            *c = c.saturating_sub(1);
            if *c == 0 {
                usage.channels.remove(&key);
            }
        }
        if usage.packets == 0 {
            peers.remove(&peer);
        }
    }
}

impl ExtInbox {
    pub(super) fn push(&mut self, server: bool, packet: peerparty_core::Packet) {
        let Some((chan, p)) = decode_ext_packet(packet) else {
            return;
        };
        let len = p.payload_len();
        if self.total_packets >= MAX_EXT_PACKETS
            || self.total_bytes.saturating_add(len) > MAX_EXT_BYTES
        {
            return;
        }
        let key = (server, chan);
        let peer = p.packet.peer;
        let queues_len = self.queues.len();
        let q_hit = self.queues.get_mut(&key);
        if q_hit.is_none() && queues_len >= MAX_EXT_CHANNELS {
            return;
        }
        if let Some(usage) = self.peers.get_mut(&peer) {
            if usage.packets >= MAX_EXT_PEER_PACKETS
                || usage.bytes.saturating_add(len) > MAX_EXT_PEER_BYTES
            {
                return;
            }
            if let Some(c) = usage.channels.get_mut(&key) {
                *c += 1;
            } else {
                if usage.channels.len() >= MAX_EXT_PEER_CHANNELS {
                    return;
                }
                usage.channels.insert(key, 1);
            }
            usage.packets += 1;
            usage.bytes += len;
        } else {
            if len > MAX_EXT_PEER_BYTES {
                return;
            }
            let usage = PeerExtUsage {
                packets: 1,
                bytes: len,
                channels: std::collections::HashMap::from([(key, 1)]),
            };
            self.peers.insert(peer, usage);
        }
        self.total_packets += 1;
        self.total_bytes += len;
        match q_hit {
            Some(q) => q.push_back(p),
            None => self.queues.entry(key).or_default().push_back(p),
        }
    }

    pub(super) fn push_batch(&mut self, server: bool, pkts: Vec<peerparty_core::Packet>) {
        for p in pkts {
            self.push(server, p);
        }
    }

    pub(super) fn peek_len(&self, server: bool, chan: i32) -> Option<usize> {
        self.queues
            .get(&(server, chan))?
            .front()
            .map(ExtPacket::payload_len)
    }

    pub(super) fn take(&mut self, server: bool, chan: i32) -> Option<ExtPacket> {
        let key = (server, chan);
        let q = self.queues.get_mut(&key)?;
        let p = q.pop_front()?;
        if q.is_empty() {
            self.queues.remove(&key);
        }
        account_removed(
            &mut self.peers,
            &mut self.total_packets,
            &mut self.total_bytes,
            key,
            p.packet.peer,
            p.payload_len(),
        );
        Some(p)
    }

    fn drop_matching(
        &mut self,
        server: bool,
        chan: Option<i32>,
        peer: peerparty_core::PeerId,
        socket: Option<&str>,
    ) {
        let Self {
            queues,
            peers,
            total_packets,
            total_bytes,
        } = self;
        queues.retain(|&key, q| {
            if key.0 != server || chan.is_some_and(|c| key.1 != c) {
                return true;
            }
            q.retain(|p| {
                if p.packet.peer == peer && socket.is_none_or(|s| p.packet.socket.as_ref() == s) {
                    account_removed(
                        peers,
                        total_packets,
                        total_bytes,
                        key,
                        p.packet.peer,
                        p.payload_len(),
                    );
                    false
                } else {
                    true
                }
            });
            !q.is_empty()
        });
    }

    pub(super) fn drop_peer(
        &mut self,
        server: bool,
        peer: peerparty_core::PeerId,
        socket: Option<&str>,
    ) {
        self.drop_matching(server, None, peer, socket);
    }

    pub(super) fn drop_channel(
        &mut self,
        server: bool,
        peer: peerparty_core::PeerId,
        socket: Option<&str>,
        chan: i32,
    ) {
        self.drop_matching(server, Some(chan), peer, socket);
    }

    pub(super) fn drain(&mut self, lan: &Lan, server: bool) {
        let mut fresh = Vec::new();
        drain_ext_from_lan(lan, server, &mut fresh);
        if !fresh.is_empty() {
            self.push_batch(server, fresh);
        }
    }
}

fn drain_ext_from_lan(lan: &Lan, server: bool, out: &mut Vec<peerparty_core::Packet>) {
    let want: fn(&str) -> bool = if server { is_to_server } else { is_steam_p2p };
    lan.receive_batch_where_channel(
        MAX_EXT_PACKETS,
        |ch, sock| ch == EXT_CHANNEL && want(sock),
        out,
    );
}

pub(super) fn next_packet_size(lan: &Lan, server: bool, chan: i32) -> Option<usize> {
    if is_direct_channel(chan) {
        let want: fn(&str) -> bool = if server { is_to_server } else { is_steam_p2p };
        return lan.next_packet_size_where(Some(chan as u8), want);
    }
    let mut ext = crate::steam::lock_sdk(&STATE.ext_inbox, "steam.p2p.ext_inbox");
    ext.drain(lan, server);
    ext.peek_len(server, chan)
}

pub(super) fn take_packet(
    lan: &Lan,
    server: bool,
    chan: i32,
) -> Option<(peerparty_core::Packet, usize)> {
    if is_direct_channel(chan) {
        let want: fn(&str) -> bool = if server { is_to_server } else { is_steam_p2p };
        return lan.receive_where(Some(chan as u8), want).map(|p| (p, 0));
    }
    let mut ext = crate::steam::lock_sdk(&STATE.ext_inbox, "steam.p2p.ext_inbox");
    ext.drain(lan, server);
    ext.take(server, chan).map(|ep| (ep.packet, ep.header_len))
}

/// What a client's ISteamNetworking reads: other players, and game servers' replies.
pub(super) fn is_steam_p2p(s: &str) -> bool {
    s == SOCKET || s == TO_CLIENT
}

pub(super) fn is_to_server(s: &str) -> bool {
    s == TO_SERVER
}
