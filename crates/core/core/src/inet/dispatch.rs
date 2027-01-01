//! UDP receive loops, periodic session/discovery tick loop, and session action dispatcher.

use super::*;

/// Maximum datagrams drained per socket wake during bursts.
pub(super) const RECV_BATCH: usize = 16;

fn is_tunnel_pkt(d: &[u8]) -> bool {
    d.len() >= HEAD && matches!(d, [MAGIC, PROTO, ..])
}

pub(super) fn recv_loop(sh: &Arc<Shared>) {
    let mut bufs: Vec<Vec<u8>> = (0..RECV_BATCH).map(|_| vec![0u8; 65536]).collect();
    let mut batch: Vec<(usize, usize, SocketAddr)> = Vec::with_capacity(RECV_BATCH);
    let mut acts = ActBuf::default();
    let mut tx = TxBatch::default();
    let mut slots = Vec::new();
    while !sh.stop.load(Ordering::Relaxed) {
        let Some((first_buf, rest_bufs)) = bufs.split_first_mut() else {
            break;
        };
        let Ok((n, from)) = sh.sock.recv_from(first_buf) else {
            continue;
        };
        batch.clear();
        batch.push((0, n, from));
        crate::sys::recv_batch_nonblocking(&sh.sock, rest_bufs, 1, &mut batch);
        let now = Instant::now();

        const TAG_OTHER: u8 = 0;
        const TAG_TUNNEL: u8 = 1;
        const TAG_RELAY_FWD: u8 = 2;
        const TAG_RELAY_CTRL: u8 = 3;
        const TAG_STUN: u8 = 4;
        const TAG_DHT: u8 = 5;

        let mut tags = [TAG_OTHER; RECV_BATCH];
        let mut has_relay = false;
        let mut has_session_pkt = false;
        for (slot_idx, &(idx, len, _)) in batch.iter().enumerate() {
            let Some(d) = bufs.get(idx).and_then(|b| b.get(..len)) else {
                continue;
            };
            let tag = if is_tunnel_pkt(d) {
                has_session_pkt = true;
                TAG_TUNNEL
            } else if relay::is_relay(d) {
                has_relay = true;
                if d.get(3) == Some(&relay::OP_FORWARD) {
                    TAG_RELAY_FWD
                } else {
                    TAG_RELAY_CTRL
                }
            } else if stun::is_stun(d) {
                TAG_STUN
            } else if dht::is_dht(d) {
                TAG_DHT
            } else {
                TAG_OTHER
            };
            if let Some(t) = tags.get_mut(slot_idx) {
                *t = tag;
            }
        }
        let relay_addr = if has_relay { sh.relay_addr() } else { None };
        if !has_session_pkt && relay_addr.is_some() {
            for (slot_idx, &(_, _, from)) in batch.iter().enumerate() {
                if relay_addr == Some(from) && tags.get(slot_idx) == Some(&TAG_RELAY_FWD) {
                    has_session_pkt = true;
                    break;
                }
            }
        }

        if has_session_pkt {
            for (slot_idx, &(idx, len, from)) in batch.iter().enumerate() {
                let tag = tags.get(slot_idx).copied().unwrap_or(TAG_OTHER);
                if tag != TAG_TUNNEL && !(tag == TAG_RELAY_FWD && relay_addr == Some(from)) {
                    continue;
                }
                let Some(d) = bufs.get_mut(idx).and_then(|b| b.get_mut(..len)) else {
                    continue;
                };
                if tag == TAG_TUNNEL {
                    on_packet_into(sh, from, d, now, &mut acts, &mut tx, &mut slots);
                } else {
                    let fwd = relay::decode(d).and_then(|frame| match frame {
                        relay::Frame::Forward {
                            room_tag,
                            src,
                            dst,
                            payload,
                        } if room_tag == sh.relay_room_tag
                            && dst == sh.relay_token
                            && src != sh.relay_token
                            && is_tunnel_pkt(payload) =>
                        {
                            let off = payload.as_ptr() as usize - d.as_ptr() as usize;
                            Some((src, off, payload.len()))
                        }
                        _ => None,
                    });
                    if let Some((src, off, plen)) = fwd
                        && let Some(slice) = d.get_mut(off..off + plen)
                    {
                        let synth = relay::synthetic_addr(&src);
                        let mut scratch = SessionScratch {
                            acts: &mut acts,
                            tx: &mut tx,
                            slots: &mut slots,
                        };
                        on_packet_relayed_into(sh, synth, slice, now, Some(src), &mut scratch);
                    }
                }
            }
            tx.flush(&sh.sock, sh.sock6.as_ref());
            run(sh, &mut acts);
        }

        for (slot_idx, &(idx, len, from)) in batch.iter().enumerate() {
            let tag = tags.get(slot_idx).copied().unwrap_or(TAG_OTHER);
            let Some(d) = bufs.get(idx).and_then(|b| b.get(..len)) else {
                continue;
            };
            match tag {
                TAG_RELAY_CTRL => {
                    if relay_addr == Some(from)
                        && let Some(frame) = relay::decode(d)
                    {
                        match frame {
                            relay::Frame::ChallengeAck { nonce, cookie } => {
                                let ok = sh.disc.lock().relay.matches_nonce(nonce);
                                if ok {
                                    let pkt = relay::encode_register(
                                        &sh.relay_room_tag,
                                        &sh.relay_token,
                                        &nonce,
                                        &cookie,
                                    );
                                    let _ = sh.sock.send_to(&pkt, from);
                                }
                            }
                            relay::Frame::Registered { nonce } => {
                                let (send_list, first_log) =
                                    sh.disc.lock().relay.on_registered(nonce, now);
                                if first_log {
                                    sh.log("relay: registered");
                                }
                                if send_list {
                                    let pkt =
                                        relay::encode_list(&sh.relay_room_tag, &sh.relay_token);
                                    let _ = sh.sock.send_to(&pkt, from);
                                }
                            }
                            relay::Frame::Peers { tokens } => {
                                sh.disc
                                    .lock()
                                    .update_relay_peers(sh.relay_token, &tokens, now);
                            }
                            relay::Frame::Forward { .. }
                            | relay::Frame::ChallengeReq { .. }
                            | relay::Frame::Register { .. }
                            | relay::Frame::List { .. } => {}
                        }
                    }
                }
                TAG_STUN => {
                    if let Some((txid, mapped)) = stun::parse_response(d) {
                        let mut disc = sh.disc.lock();
                        if let Some(server) = disc.stun_tx.remove(&txid) {
                            if disc.stun_mapped.insert(server, mapped) != Some(mapped) {
                                sh.log(&format!(
                                    "stun: {} sees us as {}",
                                    redact::RedactedAddr::new(server),
                                    redact::RedactedOwnAddr::new(mapped)
                                ));
                                sh.nat_stride.store(
                                    Nat::stride(disc.stun_mapped.values().copied()).unwrap_or(0),
                                    Ordering::Relaxed,
                                );
                            }
                            disc.selves.insert(mapped);
                        }
                    }
                }
                TAG_DHT => {
                    let mut disc = sh.disc.lock();
                    if let Some(x) = &mut disc.dht {
                        let before = x.external;
                        x.handle(from, d);
                        if let Some(e) = x.external
                            && before != Some(e)
                        {
                            record_self(&mut disc.selves, e);
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// The IPv6 socket: data packets for sessions that began over IPv4 (on_packet matches
/// them by the addresses the peer sent), and handshakes for sessions that run over IPv6
/// from the start (an IPv6 address in PEERPARTY_INET_PEERS).
pub(super) fn recv6_loop(sh: &Arc<Shared>) {
    let Some(sock) = &sh.sock6 else { return };
    let mut bufs: Vec<Vec<u8>> = (0..RECV_BATCH).map(|_| vec![0u8; 65536]).collect();
    let mut batch: Vec<(usize, usize, SocketAddr)> = Vec::with_capacity(RECV_BATCH);
    let mut acts = ActBuf::default();
    let mut tx = TxBatch::default();
    let mut slots = Vec::new();
    while !sh.stop.load(Ordering::Relaxed) {
        let Some((first_buf, rest_bufs)) = bufs.split_first_mut() else {
            break;
        };
        let Ok((n, from)) = sock.recv_from(first_buf) else {
            continue;
        };
        batch.clear();
        batch.push((0, n, from));
        crate::sys::recv_batch_nonblocking(sock, rest_bufs, 1, &mut batch);
        let now = Instant::now();
        let is_v6_pkt = |d: &[u8]| {
            is_tunnel_pkt(d) && matches!(d.get(2), Some(&(T_INIT | T_CONFIRM | T_DATA | T_COOKIE)))
        };
        if !batch.iter().any(|&(idx, len, _)| {
            bufs.get(idx)
                .and_then(|b| b.get(..len))
                .is_some_and(is_v6_pkt)
        }) {
            continue;
        }
        for &(idx, len, from) in &batch {
            let Some(d) = bufs.get_mut(idx).and_then(|b| b.get_mut(..len)) else {
                continue;
            };
            if is_v6_pkt(d) {
                on_packet_into(sh, from, d, now, &mut acts, &mut tx, &mut slots);
            }
        }
        tx.flush(&sh.sock, sh.sock6.as_ref());
        run(sh, &mut acts);
    }
}

pub(super) fn tick_loop(sh: &Arc<Shared>) {
    let mut slots = Vec::new();
    let mut acts = ActBuf::default();
    let mut tx = TxBatch::default();
    while !sh.stop.load(Ordering::Relaxed) {
        let now = Instant::now();
        tick_sessions_into(sh, now, &mut slots, &mut acts, &mut tx);
        tx.flush(&sh.sock, sh.sock6.as_ref());
        run(sh, &mut acts);
        if sh.naps.nap(TICK) {
            return;
        }
    }
}

pub(super) fn run(sh: &Arc<Shared>, acts: &mut ActBuf) {
    const INLINE_DGRAMS: usize = 16;
    let empty: &[u8] = &[];
    let fallback_addr = SocketAddr::from(([0, 0, 0, 0], 0));
    let mut dgrams = [(fallback_addr, empty); INLINE_DGRAMS];
    let mut dgram_len = 0usize;
    let flush_dgrams = |dgrams: &[(SocketAddr, &[u8]); INLINE_DGRAMS], len: &mut usize| {
        if *len > 0 {
            if let Some(batch) = dgrams.get(..*len) {
                sh.host.tunnel_dgrams(batch);
            }
            *len = 0;
        }
    };
    for a in acts.acts.drain(..) {
        if let Act::Dgram(mesh, range) = a {
            if let Some(slice) = acts.dgram_bytes.get(range) {
                if let Some(slot) = dgrams.get_mut(dgram_len) {
                    *slot = (mesh, slice);
                    dgram_len += 1;
                }
                if dgram_len == INLINE_DGRAMS {
                    flush_dgrams(&dgrams, &mut dgram_len);
                }
            }
            continue;
        }
        flush_dgrams(&dgrams, &mut dgram_len);
        match a {
            Act::Bridge(addr, epoch, id) => start_bridge(sh, addr, epoch, id),
            Act::Dgram(..) => continue,
            Act::Gone(bridge, leaving) => {
                if let Some(b) = bridge {
                    // Mark the tunnel down (and `leaving`) before closing the pipe so
                    // `mesh`'s reader cannot observe EOF and run `disconnected()` first.
                    sh.host.tunnel_down(b.mesh, leaving);
                    // Not cut: the mesh reader still drains what already came from the
                    // peer before seeing EOF.
                    b.finish();
                    sh.host.tunnel_closed(b.mesh);
                }
            }
            Act::Log(s) => sh.log(&s),
            Act::Ended(addr, up) => {
                if up {
                    sh.clear_dup_rejections();
                }
                sh.push_ended(addr, up);
            }
            Act::Heard(addr) => {
                let now = Instant::now();
                let mut d = sh.disc.lock();
                d.given_up.remove(&addr);
                if d.cands.len() < MAX_CANDS || d.cands.contains_key(&addr) {
                    let c = d.cands.entry(addr).or_insert_with(|| Cand::new(false, now));
                    c.answered = true;
                    c.fails = 0;
                    c.seen = now;
                }
            }
            Act::Ban(addr) => {
                sh.disc.lock().ban(addr, Instant::now());
            }
            Act::RememberPin(id, key) => {
                if let Some(p) = &sh.pubs {
                    p.pins.remember(id, &key);
                }
            }
        }
    }
    flush_dgrams(&dgrams, &mut dgram_len);
    acts.clear_bytes();
}
