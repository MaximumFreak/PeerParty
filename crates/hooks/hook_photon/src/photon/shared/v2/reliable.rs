use super::*;

/// Fusion 2's `Fusion.Sockets.ReliableId` size in bytes.
pub(in crate::photon) const RELIABLE_ID_SIZE: usize = 48;
/// Fusion's `NetPeerGroup.SendReliable` slice cap (`0x440`), small enough to go unfragmented.
pub(super) const RELIABLE_SLICE_MAX: usize = 1088;
/// Outgoing `NOTIFY_RELIABLE` packets per peer per tick, so a large transfer can't overrun
/// the 64-bit notify ack mask.
const RELIABLE_PER_TICK: usize = 4;
/// Per-peer byte caps on buffered out-of-order incoming slices and queued outgoing slices.
const RELIABLE_IN_BYTES_MAX: usize = 1 << 20;
const RELIABLE_OUT_BYTES_MAX: usize = 8 << 20;

/// Fusion 2's 48-byte `Fusion.Sockets.ReliableId` header on a `NOTIFY_RELIABLE` packet.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::photon) struct ReliableId {
    /// Per-connection sequence (32-bit masked in `ReliableBuffer`, starting at 1).
    pub sequence: u64,
    pub slice_len: i32,
    pub total_len: i32,
    /// Sender's 0-based `PlayerId` (`raw PlayerRef - 1`; `-1` = None).
    pub source: i32,
    /// Sender's monotonically increasing transfer counter.
    pub source_send: i32,
    /// Target's 0-based `PlayerId` (`-1` = Server / `PlayerRef.None`, `-2` = `MasterClient`).
    pub target: i32,
    pub key: [i32; 4],
    pub padding: i32,
}

impl ReliableId {
    pub(super) fn read(b: &[u8]) -> Option<ReliableId> {
        if b.len() < RELIABLE_ID_SIZE {
            return None;
        }
        let i32_at = |at: usize| -> Option<i32> {
            let bytes: [u8; 4] = b.get(at..at.checked_add(4)?)?.try_into().ok()?;
            Some(i32::from_le_bytes(bytes))
        };
        let sequence = u64::from_le_bytes(b.get(0..8)?.try_into().ok()?);
        Some(ReliableId {
            sequence,
            slice_len: i32_at(8)?,
            total_len: i32_at(12)?,
            source: i32_at(16)?,
            source_send: i32_at(20)?,
            target: i32_at(24)?,
            key: [i32_at(28)?, i32_at(32)?, i32_at(36)?, i32_at(40)?],
            padding: i32_at(44)?,
        })
    }

    pub(super) fn bytes(&self) -> [u8; RELIABLE_ID_SIZE] {
        let mut b = [0u8; RELIABLE_ID_SIZE];
        b[0..8].copy_from_slice(&self.sequence.to_le_bytes());
        b[8..12].copy_from_slice(&self.slice_len.to_le_bytes());
        b[12..16].copy_from_slice(&self.total_len.to_le_bytes());
        b[16..20].copy_from_slice(&self.source.to_le_bytes());
        b[20..24].copy_from_slice(&self.source_send.to_le_bytes());
        b[24..28].copy_from_slice(&self.target.to_le_bytes());
        for (i, k) in self.key.iter().enumerate() {
            if let Some(dst) = b.get_mut(28 + i * 4..32 + i * 4) {
                dst.copy_from_slice(&k.to_le_bytes());
            }
        }
        b[44..48].copy_from_slice(&self.padding.to_le_bytes());
        b
    }
}

/// One slice of a Fusion 2 reliable data transfer.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::photon) struct ReliableSlice {
    pub id: ReliableId,
    pub data: Vec<u8>,
}

impl Server {
    /// An incoming `NOTIFY_RELIABLE` packet's body (after the 14-byte notify header).
    pub(in crate::photon) fn reliable_v2(&mut self, actor: i32, body: &[u8]) {
        let Some(id) = ReliableId::read(body) else {
            self.parse_failed(actor, "reliable data header", 0, body.len(), None);
            return;
        };
        let Ok(slice_len) = usize::try_from(id.slice_len) else {
            self.parse_failed(actor, "reliable data slice length", 0, body.len(), None);
            return;
        };
        let Some(end) = RELIABLE_ID_SIZE.checked_add(slice_len) else {
            self.parse_failed(actor, "reliable data payload", 0, body.len(), None);
            return;
        };
        let Some(payload) = (slice_len != 0 && id.total_len >= id.slice_len)
            .then(|| body.get(RELIABLE_ID_SIZE..end))
            .flatten()
        else {
            self.parse_failed(actor, "reliable data payload", 0, body.len(), None);
            return;
        };
        let slice = ReliableSlice {
            id,
            data: payload.to_vec(),
        };
        let seq = id.sequence as u32;
        let Some(c) = self.conns.get_mut(&actor) else {
            return;
        };
        let d = seq.wrapping_sub(c.reliable_in_seq) as i32;
        if d <= 0 || d > AHEAD_MAX as i32 {
            return;
        }
        if d > 1 {
            if !c.reliable_in_waiting.contains_key(&seq) {
                let held: usize = c.reliable_in_waiting.values().map(|s| s.data.len()).sum();
                if c.reliable_in_waiting.len() < AHEAD_MAX as usize
                    && held.saturating_add(slice.data.len()) <= RELIABLE_IN_BYTES_MAX
                {
                    c.reliable_in_waiting.insert(seq, slice);
                }
            }
            return;
        }
        c.reliable_in_seq = seq;
        let mut ready = vec![slice];
        while let Some(next) = c
            .reliable_in_waiting
            .remove(&c.reliable_in_seq.wrapping_add(1))
        {
            c.reliable_in_seq = c.reliable_in_seq.wrapping_add(1);
            ready.push(next);
        }
        for s in ready {
            self.route_reliable_v2(actor, s);
        }
    }

    fn route_reliable_v2(&mut self, actor: i32, mut slice: ReliableSlice) {
        let Some(from_player) = self.conns.get(&actor).map(|c| c.player as i32) else {
            return;
        };
        slice.id.source = from_player;
        let size = if slice.id.slice_len == slice.id.total_len {
            format!("{} bytes", slice.id.slice_len)
        } else {
            format!("{}/{} bytes", slice.id.slice_len, slice.id.total_len)
        };
        let to_session = slice.id.target == -1 || slice.id.target == -2;
        let target_actor = if to_session {
            let master_raw = self.master_raw();
            if master_raw > 0 {
                self.conns
                    .iter()
                    .find(|(_, c)| c.raw_player() == master_raw)
                    .map(|(a, _)| *a)
            } else {
                None
            }
        } else if slice.id.target >= 0 {
            self.conns
                .iter()
                .find(|(_, c)| c.player as i32 == slice.id.target)
                .map(|(a, _)| *a)
        } else {
            None
        };
        let Some(to_actor) = target_actor else {
            let dest = if to_session {
                "session (no master client)".to_string()
            } else {
                format!("player {} (not connected)", slice.id.target)
            };
            self.log.push(format!(
                "photon: Fusion 2 Shared: reliable data from player {from_player} to {dest} dropped: {size}, key {:?}, send #{}",
                slice.id.key, slice.id.source_send
            ));
            return;
        };
        let Some(to_player) = self.conns.get(&to_actor).map(|c| c.player as i32) else {
            return;
        };
        if to_session {
            slice.id.target = to_player;
        }
        let chunks = slice.data.len().div_ceil(RELIABLE_SLICE_MAX);
        let Some(to_conn) = self.conns.get_mut(&to_actor) else {
            return;
        };
        let queued_bytes: usize = to_conn.reliable_out.iter().map(|s| s.data.len()).sum();
        if to_conn.reliable_out.len() + chunks > OUT_MAX
            || queued_bytes.saturating_add(slice.data.len()) > RELIABLE_OUT_BYTES_MAX
        {
            self.log.push(format!(
                "photon: Fusion 2 Shared: reliable data from player {from_player} to player {to_player} (actor {to_actor}) dropped (queue full): {size}, key {:?}, send #{}",
                slice.id.key, slice.id.source_send
            ));
            return;
        }
        for chunk in slice.data.chunks(RELIABLE_SLICE_MAX) {
            to_conn.reliable_out_seq = to_conn.reliable_out_seq.wrapping_add(1);
            let mut id = slice.id;
            id.sequence = u64::from(to_conn.reliable_out_seq);
            id.slice_len = chunk.len() as i32;
            to_conn.reliable_out.push_back(ReliableSlice {
                id,
                data: chunk.to_vec(),
            });
        }
        let via = if to_session {
            format!("session -> master player {to_player} (actor {to_actor})")
        } else {
            format!("player {to_player} (actor {to_actor})")
        };
        self.log.push(format!(
            "photon: Fusion 2 Shared: reliable data from player {from_player} to {via}: {size}, key {:?}, send #{}",
            slice.id.key, slice.id.source_send
        ));
    }

    /// Sends queued `NOTIFY_RELIABLE` slices to `actor`, unfragmented (`fragment = 0`):
    /// Fusion's `NetPeerGroup.HandlePacketNotifyData` only dispatches reliable data when
    /// `fragment == 0`, so slices are kept at or under `RELIABLE_SLICE_MAX`.
    pub(in crate::photon) fn send_reliable_v2(&mut self, actor: i32, out: &mut Out) {
        for _ in 0..RELIABLE_PER_TICK {
            let Some(c) = self.conns.get_mut(&actor) else {
                break;
            };
            let Some(slice) = c.reliable_out.pop_front() else {
                break;
            };
            c.send_seq = c.send_seq.wrapping_add(1);
            let h = Notify {
                kind: packet::NOTIFY_RELIABLE,
                fragment: 0,
                seq: c.send_seq,
                ack: c.recv_seq,
                mask: c.recv_mask,
            };
            let mut bytes =
                Vec::with_capacity(packet::HEADER + RELIABLE_ID_SIZE + slice.data.len());
            bytes.extend_from_slice(&h.bytes());
            bytes.extend_from_slice(&slice.id.bytes());
            bytes.extend_from_slice(&slice.data);
            c.window.push_back(Envelope {
                seq: c.send_seq,
                objects: Vec::new(),
                destroys: Vec::new(),
                messages: Vec::new(),
                globals: None,
                reliable: Some(slice),
            });
            let mut evicted = Vec::new();
            while c.window.len() > 1024 {
                if let Some(e) = c.window.pop_front() {
                    evicted.push(e);
                }
            }
            out.push((actor, bytes));
            if !evicted.is_empty() {
                self.requeue_lost(actor, evicted);
            }
        }
    }
}
