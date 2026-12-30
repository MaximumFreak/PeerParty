//! The first Quazal games on PC (around 2010): PRUDP V0 on the stream "OldRVSec". They differ from what `handle_datagram` speaks in four ways, so
//! their connections are kept here, and only their requests go to the common handlers:
//! - a packet carries the connection signature of the side it goes to;
//! - a payload starts with a compression byte (0: as is, else zlib follows), then the whole
//!   is encrypted with RC4 from the key's start, packet by packet;
//! - one socket carries two connections, the player's and the "Tracking" user's, told apart
//!   by the port in the packet's source byte;
//! - a login gives a real ticket, encrypted with a key made from the user's password, which
//!   the game opens and answers with at the Secure server.

use super::*;

#[path = "quazal_classic_matches.rs"]
pub(crate) mod matches;
#[path = "quazal_classic_services.rs"]
mod services;

/// The stream type of these games, in the upper half of the source byte.
const OLD_RV_SEC: u8 = 3;
/// The user of the game's own statistics, which logs in beside the player.
const TRACKING: &str = "Tracking";
const TRACKING_PID: u32 = 105;
const TRACKING_PASSWORD: &str = "JaDe!";
/// What the game uses for a player, whose Ubisoft password it does not know.
const PLAYER_PASSWORD: &str = "UbiDummyPwd";
/// The servers' own ids, as the original ones numbered them.
const AUTH_SERVER_PID: u32 = 1;
const SECURE_SERVER_PID: u32 = 2;
/// Quazal's own protocols are numbered below this, the same for every game; from here on each
/// game numbers its own, and the common handlers' numbers are those of others.
const FIRST_OF_THE_GAMES: u16 = 100;
/// The most a DATA packet carries before it is cut.
const MAX_CHUNK: usize = 963;

/// One user's connection.
struct Conn {
    checksum_key: u8,
    /// The signature the game gave: what our packets carry.
    their_sig: Vec<u8>,
    pid: u32,
    /// Our next sequence number, unreliable and reliable packets apart.
    next_seq: [u16; 2],
    partial: Vec<u8>,
    /// True after a fragmented message exceeds `MAX_RMC_SIZE` until the trailing fragment (`0`).
    frag_dropping: bool,
    /// The answers to the last reliable packets, for one the game sends again.
    answered: VecDeque<(u16, Vec<Vec<u8>>)>,
    /// The last request, which what we send unasked goes the way of.
    last: Option<(Instant, PrudpPacket)>,
    /// The number of our own last request.
    calls: u32,
}

#[derive(Default)]
pub(super) struct Classic {
    conns: HashMap<(SocketAddr, u8), Conn>,
    conn_order: VecDeque<(SocketAddr, u8)>,
}

impl Classic {
    fn evict_oldest_conn(&mut self) {
        while self.conns.len() >= MAX_PEERS {
            let Some(oldest) = self.conn_order.pop_front() else {
                break;
            };
            self.conns.remove(&oldest);
        }
    }

    /// The replies to a datagram of these games; `None` for any other, which is not ours.
    pub(super) fn handle(
        &mut self,
        server: &mut QuazalEndpoint,
        data: &[u8],
        peer: SocketAddr,
    ) -> Option<Vec<Vec<u8>>> {
        let id = *data.first()?;
        if id >> 4 != OLD_RV_SEC {
            return None;
        }
        let pkt = PrudpPacket::parse_with_hints(data, Some(PrudpVersion::V0Classic), None)
            .filter(|p| p.version == PrudpVersion::V0Classic && p.checksum_len == 1)?;
        if pkt.flags & FLAG_ACK != 0 {
            return Some(Vec::new());
        }
        if pkt.pkt_type == TYPE_SYN {
            let key = (peer, id);
            let conn = Conn {
                checksum_key: pkt.infer_v0_checksum_key(data)?,
                their_sig: pkt.signature.clone(),
                pid: 0,
                next_seq: [1; 2],
                partial: Vec::new(),
                frag_dropping: false,
                answered: VecDeque::new(),
                last: None,
                calls: 0,
            };
            let ack = conn.ack(&pkt, &conn_sig_for(pkt.version, 0x42), Vec::new());
            if let Some(slot) = self.conns.get_mut(&key) {
                *slot = conn;
            } else {
                self.evict_oldest_conn();
                self.conn_order.push_back(key);
                self.conns.insert(key, conn);
            }
            return Some(vec![ack]);
        }
        let conn = self.conns.get_mut(&(peer, id))?;
        if !pkt.verify_v0_checksum(data, conn.checksum_key) {
            return Some(Vec::new());
        }
        Some(match pkt.pkt_type {
            TYPE_CONNECT => {
                conn.their_sig = pkt.conn_sig.clone();
                if pkt.payload.is_empty() {
                    vec![conn.ack(&pkt, &[], Vec::new())]
                } else if let Some(proof) = conn.open_connect(&pkt.payload) {
                    let ours = conn_sig_for(pkt.version, 0x42);
                    vec![conn.ack(&pkt, &ours, proof)]
                } else {
                    crate::log!("ubisoft quazal: a CONNECT with a ticket that is not ours");
                    Vec::new()
                }
            }
            TYPE_DATA => conn.data(server, &pkt, peer),
            TYPE_DISCONNECT => {
                let ack = conn.ack(&pkt, &[], Vec::new());
                self.conns.remove(&(peer, id));
                self.conn_order.retain(|k| *k != (peer, id));
                vec![ack]
            }
            _ => vec![conn.ack(&pkt, &[], Vec::new())],
        })
    }

    /// The packets of the next message for the player, and where they go; none while the player
    /// is not signed in.
    pub(super) fn message(&mut self) -> Option<(SocketAddr, Vec<Vec<u8>>)> {
        let ((peer, _), conn) = self
            .conns
            .iter_mut()
            .filter(|(_, c)| c.pid != 0 && c.pid != TRACKING_PID && c.last.is_some())
            .max_by_key(|(_, c)| c.last.as_ref().map(|(at, _)| *at))?;
        let (_, last) = conn.last.clone()?;
        let request = super::super::invites::next_request(conn.calls + 1)
            .or_else(|| matches::added::next_request(conn.calls + 1))?;
        conn.calls += 1;
        Some((*peer, conn.send(&last, &request)))
    }
}

impl Conn {
    fn ack(&self, req: &PrudpPacket, conn_sig: &[u8], payload: Vec<u8>) -> Vec<u8> {
        let ack = prudp::build_ack(req, conn_sig.to_vec());
        self.wire(&PrudpPacket {
            payload,
            signature: self.their_sig.clone(),
            ..ack
        })
    }

    /// `pkt` as these games read it: no size field, the payload wrapped.
    fn wire(&self, pkt: &PrudpPacket) -> Vec<u8> {
        let bare = PrudpPacket {
            payload: Vec::new(),
            ..pkt.clone()
        };
        let mut out = bare.encode_with_csum_len(self.checksum_key, false);
        out.pop();
        if !pkt.payload.is_empty() {
            out.extend(wrap(&pkt.payload));
        }
        out.push(prudp::checksum_v0_u8(self.checksum_key, &out));
        out
    }

    /// Reads the ticket a login gave, which the game sends to the Secure server with a number
    /// encrypted with the ticket's key; the answer is that number plus one.
    fn open_connect(&mut self, payload: &[u8]) -> Option<Vec<u8>> {
        let payload = unwrap(payload)?;
        let mut r = DdlReader::new(&payload);
        let (pid, key) = valid_session_ticket(&r.read_buffer()?)?;
        let mut proof = r.read_buffer()?;
        let sealed = proof.len().checked_sub(16)?;
        let mac = proof.split_off(sealed);
        if !peerparty_protocol::transport::ct_eq(&prudp::hmac_md5(&key, &proof), &mac) {
            crate::log!("ubisoft quazal: a CONNECT signed otherwise than expected");
            return None;
        }
        Rc4::new(&key).apply(&mut proof);
        let mut r = DdlReader::new(&proof);
        let (_pid, _cid, number) = (r.read_u32()?, r.read_u32()?, r.read_u32()?);
        self.pid = pid;
        let mut w = DdlWriter::new();
        w.write_buffer(&number.wrapping_add(1).to_le_bytes());
        Some(w.into_bytes())
    }

    fn data(
        &mut self,
        server: &mut QuazalEndpoint,
        pkt: &PrudpPacket,
        peer: SocketAddr,
    ) -> Vec<Vec<u8>> {
        let reliable = pkt.flags & prudp::FLAG_RELIABLE != 0;
        if reliable && let Some((_, said)) = self.answered.iter().find(|a| a.0 == pkt.seq_id) {
            return said.clone();
        }
        self.last = Some((Instant::now(), pkt.clone()));
        let mut replies = vec![self.ack(pkt, &[], Vec::new())];
        let Some(part) = unwrap(&pkt.payload) else {
            crate::log!("ubisoft quazal: a request that cannot be read");
            return replies;
        };
        if self.frag_dropping {
            if pkt.fragment_id == 0 {
                self.frag_dropping = false;
            }
            return replies;
        }
        if self.partial.len().saturating_add(part.len()) > rmc::MAX_RMC_SIZE {
            self.partial.clear();
            if pkt.fragment_id != 0 {
                self.frag_dropping = true;
            }
            return replies;
        }
        self.partial.extend(part);
        if pkt.fragment_id == 0 {
            let whole = std::mem::take(&mut self.partial);
            super::super::packet_trace::answer_to_us(&whole);
            for req in rmc::parse_rmc_requests(&whole) {
                let answer = self.answer(server, &req, peer);
                super::super::packet_trace::request(&req, &answer);
                replies.extend(self.send(pkt, &answer));
            }
        }
        if reliable {
            if self.answered.len() >= MAX_RECENT_SEQS {
                self.answered.pop_front();
            }
            self.answered.push_back((pkt.seq_id, replies.clone()));
        }
        replies
    }

    /// An answer's packets: one unreliable, or reliable ones when it has to be cut.
    fn send(&mut self, req: &PrudpPacket, answer: &[u8]) -> Vec<Vec<u8>> {
        let parts = prudp::fragment_payload(answer, MAX_CHUNK);
        let cut = parts.len() > 1;
        let mut out = Vec::with_capacity(parts.len());
        for (fragment, payload) in parts {
            let Some(next) = self.next_seq.get_mut(usize::from(cut)) else {
                continue;
            };
            let seq = *next;
            *next = next.wrapping_add(1).max(1);
            let mut pkt = prudp::build_data(req, seq, fragment, payload);
            pkt.signature = self.their_sig.clone();
            pkt.flags = prudp::FLAG_NEED_ACK;
            if cut {
                pkt.flags |= prudp::FLAG_RELIABLE;
            }
            out.push(self.wire(&pkt));
        }
        out
    }

    /// Logging in is these games' own; the rest goes to the common handlers.
    fn answer(
        &mut self,
        server: &mut QuazalEndpoint,
        req: &RmcRequest,
        peer: SocketAddr,
    ) -> Vec<u8> {
        let mut r = DdlReader::new(&req.params);
        let mut w = DdlWriter::new();
        w.write_u32(RESULT_OK);
        match (req.protocol_id, req.method_id) {
            // Login (the Tracking user), LoginEx (the player).
            (PROTO_TICKET_GRANTING, 1 | 2) => {
                let tracking = r.read_string().is_some_and(|name| name == TRACKING);
                self.pid = if tracking { TRACKING_PID } else { local_pid() };
                if !tracking {
                    matches::forget_mine();
                }
                w.write_u32(self.pid);
                w.write_buffer(&ticket(self.pid, AUTH_SERVER_PID));
                w.write_string(&format!(
                    "prudps:/address={};port={};CID=1;PID={SECURE_SERVER_PID};sid=1;stream=3;type=2",
                    server.server_ip, server.secure_port
                ));
                w.write_u32(0); // the special protocols, none
                w.write_string(""); // and their server
                w.write_string(""); // the server's build, or its message
            }
            // RequestTicket: whose, and for which server.
            // Ignore arbitrary wire-supplied PIDs so unauthenticated requests cannot trigger
            // repeated 65k-round MD5 derivations in `user_key`.
            (PROTO_TICKET_GRANTING, 3) => {
                let _requested = r.read_u32();
                let user = self.pid;
                let target = r.read_u32().unwrap_or(SECURE_SERVER_PID);
                w.write_buffer(&ticket(user, target));
            }
            // Register, RegisterEx: the game learns the address it is seen at.
            (PROTO_SECURE_CONNECTION, 1 | 4) => {
                let lan_ip = super::super::reachable_lan_ip(server.server_ip);
                let port = peer.port();
                let sid = if self.pid == TRACKING_PID { 14 } else { 15 };
                let seen = format!("prudps:/address={lan_ip};port={port};sid={sid};type=3");
                if self.pid != TRACKING_PID {
                    store().lock().register_url(self.pid, seen.clone());
                }
                w.write_u32(NEXT_CONN_ID.fetch_add(1, Ordering::Relaxed));
                w.write_string(&seen);
            }
            _ => {
                if let Some(result) = services::answer(req).or_else(|| matches::answer(req)) {
                    return rmc::encode_rmc_success(
                        req.protocol_id,
                        req.call_id,
                        req.method_id,
                        &result,
                    );
                }
                if req.protocol_id >= FIRST_OF_THE_GAMES {
                    return rmc::encode_rmc_error(req.protocol_id, req.call_id, ERR_UNIMPLEMENTED);
                }
                server.peer_state(peer).pid = self.pid;
                return server.dispatch_rmc(req, peer);
            }
        }
        rmc::encode_rmc_success(req.protocol_id, req.call_id, req.method_id, &w.into_bytes())
    }
}

/// A payload as it travels. Ours are sent as they are: each packet says whether it is
/// compressed.
fn wrap(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 1);
    out.push(0);
    out.extend_from_slice(payload);
    Rc4::new(DEFAULT_RC4_KEY).apply(&mut out);
    out
}

pub(crate) fn unwrap(wire: &[u8]) -> Option<Vec<u8>> {
    let mut plain = wire.to_vec();
    Rc4::new(DEFAULT_RC4_KEY).apply(&mut plain);
    let (&compressed, body) = plain.split_first()?;
    if compressed == 0 {
        return Some(body.to_vec());
    }
    miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(body, rmc::MAX_RMC_SIZE).ok()
}

/// A user's key: MD5 over the password, again and again.
pub(super) fn user_key(pid: u32) -> [u8; 16] {
    const MAX_KEY_CACHE: usize = 64;
    #[derive(Default)]
    struct KeyCache {
        keys: HashMap<u32, [u8; 16]>,
        order: VecDeque<u32>,
    }
    static CACHE: OnceLock<peerparty_core::sync::traced::Mutex<KeyCache>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| {
        peerparty_core::sync::traced::Mutex::new("ubisoft.quazal.user_keys", KeyCache::default())
    });
    if let Some(&key) = cache.lock().keys.get(&pid) {
        return key;
    }
    let password = if pid == TRACKING_PID {
        TRACKING_PASSWORD
    } else {
        PLAYER_PASSWORD
    };
    let mut key = prudp::md5(password.as_bytes());
    for _ in 1..65_000 + pid % 1024 {
        key = prudp::md5(&key);
    }
    let mut c = cache.lock();
    if !c.keys.contains_key(&pid) {
        while c.keys.len() >= MAX_KEY_CACHE {
            let Some(oldest) = c.order.pop_front() else {
                break;
            };
            c.keys.remove(&oldest);
        }
        c.order.push_back(pid);
    }
    c.keys.insert(pid, key);
    key
}

/// The ticket of user `pid` for server `target`: a new session key, and what the game gives
/// back unread to that server (our own ticket blob, with the same key).
fn ticket(pid: u32, target: u32) -> Vec<u8> {
    let session_key = generate_session_rc4_key();
    store().lock().store_session_key(pid, session_key);
    let mut w = DdlWriter::new();
    w.write_u32(target);
    w.write_buffer(&encode_session_ticket(pid, &session_key));
    let mut out = session_key.to_vec();
    out.extend(w.into_bytes());
    let key = user_key(pid);
    Rc4::new(&key).apply(&mut out);
    let mac = prudp::hmac_md5(&key, &out);
    out.extend(mac);
    out
}

#[cfg(test)]
#[path = "quazal_classic_tests.rs"]
mod tests;
