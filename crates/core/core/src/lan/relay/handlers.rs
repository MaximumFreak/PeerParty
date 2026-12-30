//! Relay message handlers split out from `lan::relay`.

use super::*;

/// The relay messages `State::handle` set aside, in order.
pub(in crate::lan) fn drain(inner: &Inner, s: &mut State) {
    if s.relay.inbox.is_empty() {
        return;
    }
    let me = inner.me;
    for (sender, msg) in std::mem::take(&mut s.relay.inbox) {
        match msg {
            Msg::Relay {
                stream,
                from,
                to,
                data,
            } if to == me => arrived(inner, s, (sender, from, stream), data),
            Msg::Relay {
                stream,
                from,
                to,
                data,
            } if from == sender => carry(inner, s, from, to, stream, data),
            Msg::RelayEnd { stream, from, to } if to == me => {
                // Dropping the sender ends our mesh's side.
                s.relay.ends.remove(&(sender, from, stream));
            }
            Msg::RelayEnd { stream, from, to }
                if from == sender && s.relay.hops.remove(&hop_key(from, to, stream)) =>
            {
                s.send_to(to, &Msg::RelayEnd { stream, from, to });
            }
            _ => {}
        }
    }
}

/// Bytes for a relayed connection that ends here: the far end's answer to our offer, or
/// sealed bytes of the connection. Anything else, or anything that doesn't open, ends
/// it (the player in between can end it anyway; it can't make it say anything).
fn arrived(inner: &Inner, s: &mut State, key: EndKey, mut data: Vec<u8>) {
    let (hop, far, stream) = key;
    let me = inner.me;
    let ok = if let Some(End { tx, queued, crypt }) = s.relay.ends.get_mut(&key) {
        match crypt {
            Crypt::Offered(mine) => {
                let far_peer = s.peers.get(&far);
                let far_key = far_peer.map(|p| p.conn.key);
                let verify_game = far_peer
                    .filter(|p| p.trust == Trust::Room)
                    .map_or(inner.game.as_str(), |p| p.conn.game.as_str());
                let keys = parse_answer(&data)
                    .zip(far_key)
                    .filter(|((blob, sig), k)| {
                        public::relay_proves(
                            k,
                            sig,
                            &answer_transcript(verify_game, far, me, stream, blob, &mine.blob),
                        )
                    })
                    .and_then(|((blob, _), _)| Keys::derive(&psk(me, far, stream), mine, &blob));
                match keys {
                    Some(keys) => {
                        *crypt = Crypt::Keyed {
                            keys,
                            sent: 0,
                            got: 0,
                        };
                        // Our side's pump waits for this.
                        inner.wake.notify_all();
                        true
                    }
                    None => false,
                }
            }
            Crypt::Keyed { keys, got, .. } => match data.split_first_mut() {
                Some((&mut DATA, sealed)) => {
                    match keys.open_in_place_slice(*got, &stream.to_le_bytes(), sealed) {
                        Some(plain) => {
                            let plain_len = plain.len();
                            *got += 1;
                            if plain_len == 0 {
                                true
                            } else {
                                data.copy_within(1..1 + plain_len, 0);
                                data.truncate(plain_len);
                                enqueue_end(tx, queued, data)
                            }
                        }
                        None => false,
                    }
                }
                _ => false,
            },
        }
    } else {
        offered(inner, s, key, data);
        return;
    };
    if !ok {
        (inner.log)(&format!(
            "lan relay from {far} through {hop}: a message that isn't the far end's: ended"
        ));
        s.relay.ends.remove(&key);
        s.send_to(
            hop,
            &Msg::RelayEnd {
                stream,
                from: me,
                to: far,
            },
        );
    }
}

/// A new relayed connection: the far end's offer, through `key.0`. Taken when the offer
/// is signed by the far end's key, from a peer whose connection to us is down (and that
/// may come back) or that shows it lost the very connection we still have, through a
/// player we trust as more than a stranger, and unless our own offer to it, which goes
/// ahead, is already out (the lower id's does).
fn offered(inner: &Inner, s: &mut State, key: EndKey, data: Vec<u8>) {
    let (hop, far, stream) = key;
    let me = inner.me;
    let refuse = |s: &mut State| {
        s.send_to(
            hop,
            &Msg::RelayEnd {
                stream,
                from: me,
                to: far,
            },
        );
    };
    let (Some((blob, from_nonce, to_nonce, sig)), Some(p)) =
        (parse_offer(&data), s.peers.get(&far))
    else {
        refuse(s);
        return;
    };
    let verify_game = if p.trust == Trust::Room {
        p.conn.game.as_str()
    } else {
        inner.game.as_str()
    };
    let signed = public::relay_proves(
        &p.conn.key,
        &sig,
        &offer_transcript(
            verify_game,
            far,
            me,
            stream,
            &blob,
            (&from_nonce, &to_nonce),
        ),
    );
    let far_down = p.phase.is_grace() && !p.bye;
    let ours_lost = p.phase.is_live() && !p.bye && (to_nonce, from_nonce) == p.conn.nonces;
    let conn = p.conn.clone();
    let hop_ok = s
        .peers
        .get(&hop)
        .is_some_and(|p| p.phase.is_live() && !p.stranger);
    let ours = s
        .relay
        .tries
        .get(&far)
        .and_then(|t| t.phase.active_probe())
        .filter(|(h, st)| s.relay.ends.contains_key(&(*h, far, *st)));
    if !signed
        || !(far_down || ours_lost)
        || !hop_ok
        || (ours.is_some() && me < far)
        || s.relay.ends.len() >= ENDS_MAX
    {
        refuse(s);
        return;
    }
    let mine = Ephemeral::new();
    let Some(keys) = Keys::derive(&psk(far, me, stream), &mine, &blob) else {
        refuse(s);
        return;
    };
    if let Some((h, st)) = ours {
        s.relay.ends.remove(&(h, far, st));
        s.send_to(
            h,
            &Msg::RelayEnd {
                stream: st,
                from: me,
                to: far,
            },
        );
    }
    if ours_lost {
        (inner.log)(&format!(
            "lan peer {far} lost its connection to us (it says so through {hop}): ours is gone too"
        ));
        conn.close();
        inner.lost(s, far);
        if !s.peers.contains_key(&far) {
            refuse(s);
            return;
        }
    }
    let sig = inner.key.sign_relay(&answer_transcript(
        &inner.game,
        me,
        far,
        stream,
        &mine.blob,
        &blob,
    ));
    let mut answer_data = Vec::with_capacity(ANSWER_LEN);
    answer_data.push(ANSWER);
    answer_data.extend_from_slice(&mine.blob);
    answer_data.extend_from_slice(&sig);
    s.send_to(
        hop,
        &Msg::Relay {
            stream,
            from: me,
            to: far,
            data: answer_data,
        },
    );
    let (tx, rx) = mpsc::channel();
    let queued = Arc::new(AtomicUsize::new(0));
    s.relay.ends.insert(
        key,
        End {
            tx,
            queued: queued.clone(),
            crypt: Crypt::Keyed {
                keys,
                sent: 0,
                got: 0,
            },
        },
    );
    // This one is our try now: no offer of ours while it comes up.
    s.relay.tries.insert(
        far,
        Try {
            phase: TryPhase::Probing {
                hop,
                stream,
                since: Instant::now(),
            },
            tried: vec![hop],
        },
    );
    let (Some(far_peer), Some(hop_peer)) = (s.peers.get(&far), s.peers.get(&hop)) else {
        s.relay.ends.remove(&key);
        refuse(s);
        return;
    };
    let trust = worse(far_peer.trust, hop_peer.trust);
    let fp = (trust == Trust::Public).then(|| public::fingerprint(&far_peer.conn.key));
    let far_name = far_peer.name.clone();
    (inner.log)(&format!("lan peer {far}: reached us through {hop}"));
    let Some(this) = inner.this.get().cloned() else {
        s.relay.ends.remove(&key);
        refuse(s);
        return;
    };
    if !answer(this, key, trust, fp, far_name, rx, queued) {
        s.relay.ends.remove(&key);
        refuse(s);
    }
}

/// Bytes between two others that we carry: a new connection only for two players both
/// in a lobby with us, and ended when the far one can't take more.
fn carry(inner: &Inner, s: &mut State, from: PeerId, to: PeerId, stream: u64, data: Vec<u8>) {
    let key = hop_key(from, to, stream);
    let refuse = |s: &mut State| {
        s.send_to(
            from,
            &Msg::RelayEnd {
                stream,
                from: to,
                to: from,
            },
        );
    };
    if !s.relay.hops.contains(&key) {
        let up = |p: PeerId| s.peers.get(&p).is_some_and(|p| p.phase.is_live());
        if !inner.relaying
            || to == from
            || !up(to)
            || !up(from)
            || !share_a_lobby(&s.lobbies, from, to)
            || s.relay.hops.len() >= HOPS_MAX
        {
            refuse(s);
            return;
        }
        s.relay.hops.insert(key);
        (inner.log)(&format!(
            "lan carrying a connection between {from} and {to}"
        ));
    }
    let Some(p) = s.peers.get_mut(&to) else {
        s.relay.hops.remove(&key);
        refuse(s);
        return;
    };
    // Away for a moment (LINK_GRACE), it's kept for replay: carried data may take half
    // of that, not all of it (past KEEP_MAX the peer's session is dropped).
    let backed_up = match p.phase {
        super::super::PeerPhase::Live => p.conn.queued_bytes() > HOP_QUEUE_MAX,
        super::super::PeerPhase::Grace { .. } | super::super::PeerPhase::Resuming { .. } => {
            p.link.kept_bytes() > crate::link::KEEP_MAX / 2
        }
    };
    if backed_up {
        (inner.log)(&format!(
            "lan stopped carrying a connection between {from} and {to}: {to} isn't keeping up"
        ));
        s.relay.hops.remove(&key);
        refuse(s);
        s.send_to(to, &Msg::RelayEnd { stream, from, to });
        return;
    }
    p.post(&Msg::Relay {
        stream,
        from,
        to,
        data,
    });
}

/// A peer left for good: the connections we carry for it end at the other end, and
/// those that ran through or to it end here.
pub(in crate::lan) fn peer_gone(s: &mut State, me: PeerId, peer: PeerId) {
    let hops: Vec<(PeerId, PeerId, u64)> = s
        .relay
        .hops
        .iter()
        .filter(|(a, b, _)| *a == peer || *b == peer)
        .copied()
        .collect();
    for (a, b, stream) in hops {
        s.relay.hops.remove(&(a, b, stream));
        let other = if a == peer { b } else { a };
        s.send_to(
            other,
            &Msg::RelayEnd {
                stream,
                from: peer,
                to: other,
            },
        );
    }
    let ends: Vec<EndKey> = s
        .relay
        .ends
        .keys()
        .filter(|(hop, far, _)| *hop == peer || *far == peer)
        .copied()
        .collect();
    for key @ (hop, far, stream) in ends {
        s.relay.ends.remove(&key);
        if far == peer && hop != peer {
            s.send_to(
                hop,
                &Msg::RelayEnd {
                    stream,
                    from: me,
                    to: far,
                },
            );
        }
    }
    s.relay.tries.remove(&peer);
}

/// Drops all relay state on engine shutdown: dropping each `End::tx` closes the
/// `peerparty-relay-in` thread and loopback socket, and clearing `ends` lets any
/// `peerparty-relay` pump blocked in `Out::Wait` exit as soon as `Inner::wake` is
/// signalled.
pub(in crate::lan) fn shutdown(s: &mut State) {
    s.relay.ends.clear();
    s.relay.hops.clear();
    s.relay.tries.clear();
    s.relay.inbox.clear();
}
