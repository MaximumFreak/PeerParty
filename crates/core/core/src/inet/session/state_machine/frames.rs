//! Inbound data-packet frame parsing and stream delivery for `inet::session::state_machine`.

use super::*;

/// Errors returned while decoding or delivering data-packet frames.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(in crate::inet) enum FrameError {
    #[error("{LEAVING}")]
    Leaving,
    #[error("")]
    Goodbye,
    #[error("too much data before the tunnel's mesh connection was up")]
    EarlyOverflow,
    #[error("our mesh stopped taking the peer's data (send queue full)")]
    SendQueueFull,
    #[error("bad segment")]
    BadSegment,
    #[error("a segment bigger than any peerparty sends")]
    SegmentTooBig,
    #[error("bad ack")]
    BadAck,
    #[error("bad datagram")]
    BadDatagram,
    #[error("bad ping")]
    BadPing,
    #[error("bad pong")]
    BadPong,
    #[error("bad addresses")]
    BadAddresses,
    #[error(transparent)]
    Hello(#[from] crate::hello::HelloError),
}

/// Delivers in-order stream bytes directly from a slice (zero intermediate `Vec<u8>` on the
/// steady-state post-Hello path) into either `early` or the bridge's ring pipe.
pub(super) fn deliver_bytes(
    mode: Mode,
    info: Option<&PeerInfo>,
    bridge: &BridgeState,
    early: &mut Vec<u8>,
    filter: &mut HelloRewriter,
    data: &[u8],
) -> Result<(), FrameError> {
    if data.is_empty() {
        return Ok(());
    }
    let (Some(b), Some(info)) = (bridge.bridge(), info) else {
        let max = if mode == Mode::Public {
            PUBLIC_MAX_EARLY
        } else {
            MAX_EARLY
        };
        if early.len().saturating_add(data.len()) > max {
            return Err(FrameError::EarlyOverflow);
        }
        early.extend_from_slice(data);
        return Ok(());
    };
    let name = (mode == Mode::Public).then_some(info.name.as_str());
    let rewritten = peer_hello(filter, data, info.id, b.mesh.port(), name)?;
    let out = rewritten.as_deref().unwrap_or(data);
    if !out.is_empty() {
        match b
            .in_pipe
            .push_slice(out, crate::inet::dgram_wire::SEND_QUEUE_MAX)
        {
            Ok(()) => {}
            Err(PushError::Full) => {
                return Err(FrameError::SendQueueFull);
            }
            Err(PushError::Closed) => {
                // When our mesh already closed gracefully (`eof`), keep draining
                // outbound stream bytes up to `FINISH_FOR` instead of aborting.
                if !b.eof.load(Ordering::Relaxed) {
                    b.closed.store(true, Ordering::Relaxed);
                }
            }
        }
    }
    Ok(())
}

/// Handles a data packet's frames. `Err` ends the session.
pub(in crate::inet) fn frames(
    s: &mut Session,
    cx: &mut Ctx,
    mut p: &[u8],
    now: Instant,
    acts: &mut ActBuf,
) -> Result<(), FrameError> {
    // One pong per packet: a packet of nothing but pings would otherwise be thousands
    // of packets back, sealed and sent one by one under the sessions' lock.
    let mut ponged = false;
    while let Some((&f, after_f)) = p.split_first() {
        p = after_f;
        match f {
            F_SEG => {
                let Some((seq, rest)) = p.split_first_chunk::<4>() else {
                    return Err(FrameError::BadSegment);
                };
                let Some((len, rest)) = rest.split_first_chunk::<2>() else {
                    return Err(FrameError::BadSegment);
                };
                let seq = u32::from_le_bytes(*seq);
                let len = u16::from_le_bytes(*len) as usize;
                if len > stream::MAX_SEG_IN {
                    return Err(FrameError::SegmentTooBig);
                }
                let (data, after_data) =
                    rest.split_at_checked(len).ok_or(FrameError::BadSegment)?;
                p = after_data;
                let mode = s.mode;
                let info = s.info.as_ref();
                let bridge = &s.bridge;
                let early = &mut s.early;
                let filter = &mut s.filter;
                s.stream.on_segment_with(seq, data, |chunk| {
                    deliver_bytes(mode, info, bridge, early, filter, chunk)
                })?;
            }
            F_ACK => {
                let Some((next, rest)) = p.split_first_chunk::<4>() else {
                    return Err(FrameError::BadAck);
                };
                let Some((sack, rest)) = rest.split_first_chunk::<8>() else {
                    return Err(FrameError::BadAck);
                };
                let next = u32::from_le_bytes(*next);
                let sack = u64::from_le_bytes(*sack);
                p = rest;
                s.stream.on_ack(next, sack, now);
            }
            F_DGRAM => {
                let Some((len, rest)) = p.split_first_chunk::<2>() else {
                    return Err(FrameError::BadDatagram);
                };
                let len = u16::from_le_bytes(*len) as usize;
                let (data, after_data) =
                    rest.split_at_checked(len).ok_or(FrameError::BadDatagram)?;
                p = after_data;
                // A mesh datagram names its sender, and our mesh takes it at its word
                // for this tunnel connection. Here is where it is known who sent it: the
                // player this session was proved to be, and no other.
                if s.info
                    .as_ref()
                    .is_none_or(|i| !crate::inet::dgram_wire::datagram_is_from(data, i.id))
                {
                    continue;
                }
                if let Some(b) = s.bridge.bridge() {
                    acts.push_dgram(b.mesh, data);
                }
            }
            F_PING => {
                let Some((t, rest)) = p.split_first_chunk::<8>() else {
                    return Err(FrameError::BadPing);
                };
                p = rest;
                if !std::mem::replace(&mut ponged, true) {
                    let mut pong = [0u8; 9];
                    pong[0] = F_PONG;
                    pong[1..9].copy_from_slice(t);
                    s.send_plain(cx, &pong, now);
                }
            }
            F_PONG => {
                let Some((t, rest)) = p.split_first_chunk::<8>() else {
                    return Err(FrameError::BadPong);
                };
                let t = u64::from_le_bytes(*t);
                p = rest;
                let sent = Duration::from_micros(t);
                s.rtt = now.duration_since(s.created).checked_sub(sent);
            }
            F_ADDRS6 => {
                let (&n, after_n) = p.split_first().ok_or(FrameError::BadAddresses)?;
                let (body, after_body) = after_n
                    .split_at_checked((n as usize).saturating_mul(18))
                    .ok_or(FrameError::BadAddresses)?;
                p = after_body;
                if cx.sock6.is_some() {
                    let mut new_alt = [SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0)); MAX_ALT];
                    let mut n_alt = 0usize;
                    for c in body.as_chunks::<18>().0 {
                        let Some((ip_bytes, port_bytes)) = c.split_first_chunk::<16>() else {
                            continue;
                        };
                        let Some(port_arr) = port_bytes.first_chunk::<2>() else {
                            continue;
                        };
                        let addr = SocketAddr::from((
                            Ipv6Addr::from(*ip_bytes),
                            u16::from_le_bytes(*port_arr),
                        ));
                        if !usable_v6(addr, cx.allow_private) {
                            continue;
                        }
                        if let Some(slot) = new_alt.get_mut(n_alt) {
                            *slot = addr;
                            n_alt += 1;
                            if n_alt == MAX_ALT {
                                break;
                            }
                        }
                    }
                    let cand = new_alt.get(..n_alt).unwrap_or(&[]);
                    let alt_changed = cand != s.alt.as_slice();
                    if alt_changed {
                        s.alt.clear();
                        s.alt.extend_from_slice(cand);
                        s.alt_gen = s.alt_gen.wrapping_add(1);
                    }
                    if s.path != s.addr && !s.alt.contains(&s.path) {
                        s.set_path(s.addr);
                    }
                    if s.path == s.addr
                        && !s.alt.is_empty()
                        && (alt_changed || s.probe_until.is_none())
                    {
                        s.probe_until = Some(now + PROBE_FOR);
                        s.next_probe = now;
                    }
                }
            }
            F_CLOSE => {
                return Err(if p.first() == Some(&CLOSE_LEAVING) {
                    FrameError::Leaving
                } else {
                    FrameError::Goodbye
                });
            }
            _ => return Ok(()), // a newer frame: skip the rest
        }
    }
    Ok(())
}
