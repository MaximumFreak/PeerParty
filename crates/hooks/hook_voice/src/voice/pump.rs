//! Voice room LAN event dispatch, public-peer sweep, incoming packet pump, and event draining.

use super::*;

/// Core events: room sockets are always accepted; players who leave the LAN leave rooms.
pub fn on_event(lan: &Lan, ev: &Event) {
    match ev {
        Event::ChanRequest { peer, socket } if socket.starts_with(SOCKET_PREFIX) => {
            if lan.knows(*peer) {
                lan.accept(*peer, socket);
            }
        }
        // A player met after we joined a room hasn't heard our join: tell them now (two
        // copies that each joined before meeting would otherwise never see each other).
        // A stranger hears of it from `sweep`.
        Event::PeerJoined(peer)
            if matches!(
                lan.peer_trust(*peer),
                Some(peerparty_core::Trust::Lan | peerparty_core::Trust::Room)
            ) =>
        {
            let rooms: Vec<String> = crate::sys::lock(&S).rooms.keys().cloned().collect();
            for room in rooms {
                lan.accept(*peer, &socket(&room));
                send(lan, *peer, &room, CH_CTRL, &[JOIN], true);
            }
        }
        Event::PeerLeft(peer) => {
            let mut s = crate::sys::lock(&S);
            for r in s.rooms.values_mut() {
                r.greeted.remove(peer);
                r.peer_left(*peer);
            }
            drop(s);
            devices::drop_peer(*peer);
        }
        _ => {}
    }
}

/// Public players and the rooms, every `SWEEP_EVERY`: one the core no longer vouches
/// for (they left the lobby we shared, or we did) is out of every room; one it has
/// come to vouch for is told of each room, as a LAN player is on arriving. Their
/// answer, or their own join, makes them a member.
pub(super) fn sweep(lan: &Lan) {
    {
        let mut s = crate::sys::lock(&S);
        if s.rooms.is_empty() || s.swept.is_some_and(|t| t.elapsed() < SWEEP_EVERY) {
            return;
        }
        s.swept = Some(Instant::now());
    }
    let strangers: Vec<(PeerId, bool)> = lan
        .peer_ids()
        .into_iter()
        .filter(|&p| lan.peer_trust(p) == Some(peerparty_core::Trust::Public))
        .map(|p| (p, lan.knows(p)))
        .collect();
    if strangers.is_empty() {
        return;
    }
    let mut greet = Vec::new();
    let mut evicted = Vec::new();
    {
        let mut s = crate::sys::lock(&S);
        for (name, r) in s.rooms.iter_mut() {
            for (p, known) in &strangers {
                if !known {
                    r.greeted.remove(p);
                    if r.peer_left(*p) {
                        evicted.push((name.clone(), *p));
                    }
                } else if r.greeted.insert(*p) && !r.members.contains(p) {
                    greet.push((name.clone(), *p));
                }
            }
        }
    }
    for (room, p) in evicted {
        devices::drop_room_peer(&room, p);
    }
    for (room, p) in greet {
        lan.accept(p, &socket(&room));
        send(lan, p, &room, CH_CTRL, &[JOIN], true);
    }
}

fn flush_deferred_audio(
    state: &mut State,
    deferred: &mut Vec<(std::sync::Arc<str>, PeerId, Frame)>,
) {
    for (sock, peer, f) in deferred.drain(..) {
        if let Some(room) = sock.strip_prefix(SOCKET_PREFIX)
            && let Some(r) = state.rooms.get_mut(room)
            && r.members.contains(&peer)
            && r.hears(peer)
            && !player_muted(peer)
        {
            r.push_event(RoomEvent::Audio(peer, f));
        }
    }
}

#[derive(Default)]
struct PumpScratch {
    /// Whether each sender is someone a room takes anything from, asked once a pass.
    known: Vec<(PeerId, bool)>,
    /// Played frames wait for the next `S` lock (next packet or end-of-pass) so FIFO order holds.
    deferred_audio: Vec<(std::sync::Arc<str>, PeerId, Frame)>,
    batch: Vec<peerparty_core::Packet>,
}

thread_local! {
    static PUMP_SCRATCH: std::cell::RefCell<PumpScratch> = const {
        std::cell::RefCell::new(PumpScratch {
            known: Vec::new(),
            deferred_audio: Vec::new(),
            batch: Vec::new(),
        })
    };
}

struct PumpScratchGuard {
    scratch: PumpScratch,
    from_tls: bool,
}

impl PumpScratchGuard {
    fn acquire() -> Self {
        let taken = PUMP_SCRATCH.with(|cell| {
            cell.try_borrow_mut()
                .ok()
                .map(|mut s| std::mem::take(&mut *s))
        });
        match taken {
            Some(scratch) => Self {
                scratch,
                from_tls: true,
            },
            None => Self {
                scratch: PumpScratch::default(),
                from_tls: false,
            },
        }
    }
}

impl Drop for PumpScratchGuard {
    fn drop(&mut self) {
        self.scratch.known.clear();
        self.scratch.deferred_audio.clear();
        self.scratch.batch.clear();
        if self.from_tls {
            PUMP_SCRATCH.with(|cell| {
                if let Ok(mut s) = cell.try_borrow_mut() {
                    *s = std::mem::take(&mut self.scratch);
                }
            });
        }
    }
}

/// Moves arrived room traffic into each room's events.
pub fn pump(lan: &Lan) {
    const PUMP_BATCH: usize = 64;
    sweep(lan);
    let mut guard = PumpScratchGuard::acquire();
    let PumpScratch {
        known,
        deferred_audio,
        batch,
    } = &mut guard.scratch;
    known.clear();
    deferred_audio.clear();
    batch.clear();
    while lan.receive_batch_where_channel(PUMP_BATCH, |_, s| s.starts_with(SOCKET_PREFIX), batch)
        > 0
    {
        for p in batch.drain(..) {
            let Some(room) = p.socket.strip_prefix(SOCKET_PREFIX) else {
                continue;
            };
            let Some(&kind) = p.data.first() else {
                continue;
            };
            // Saying "join", or sending audio, used to be all it took to be sent the
            // room's microphones.
            if kind != LEAVE {
                let is_known =
                    if let Some((_, k)) = known.iter().copied().find(|(peer, _)| *peer == p.peer) {
                        k
                    } else {
                        let k = lan.knows(p.peer);
                        known.push((p.peer, k));
                        k
                    };
                if !is_known {
                    continue;
                }
            }
            let mut reply = false;
            let mut left = false;
            let mut pending_dec: Option<std::sync::Arc<Mutex<Opus>>> = None;
            let mut play_gains: Option<[f32; 2]> = None;
            let mut play_frame: Option<Frame> = None;
            {
                let mut s = crate::sys::lock(&S);
                flush_deferred_audio(&mut s, deferred_audio);
                let Some(r) = s.rooms.get_mut(room) else {
                    continue;
                };
                match kind {
                    JOIN | HERE => {
                        if r.members.insert(p.peer) {
                            r.push_event(RoomEvent::Joined(p.peer));
                        }
                        reply = kind == JOIN;
                    }
                    LEAVE => {
                        left = r.peer_left(p.peer);
                    }
                    AUDIO | OPUS => {
                        if !r.members.contains(&p.peer) {
                            r.members.insert(p.peer);
                            r.push_event(RoomEvent::Joined(p.peer));
                        }
                        if same_room_here(p.peer) {
                            // Another copy of this session: its player is in the room here.
                        } else if quiet_copy() {
                            // Player 1's copy plays it: who's speaking is all this one shows.
                            if r.hears(p.peer)
                                && !player_muted(p.peer)
                                && r.heard.insert(p.peer, Instant::now()).is_none()
                            {
                                r.push_event(RoomEvent::Speaking(p.peer, true));
                            }
                        } else if r.hears(p.peer) && !player_muted(p.peer) {
                            if kind == OPUS {
                                pending_dec = Some(std::sync::Arc::clone(&r.opus_dec));
                            } else if let Some(f) = decode_audio(&p.data) {
                                if r.heard.insert(p.peer, Instant::now()).is_none() {
                                    r.push_event(RoomEvent::Speaking(p.peer, true));
                                }
                                if r.device_out && !r.no_play.contains(&p.peer) {
                                    let gain = r.volume_out
                                        * r.peer_volume.get(&p.peer).copied().unwrap_or(1.0);
                                    let [l, ri] =
                                        pan_gains(r.peer_pan.get(&p.peer).copied().unwrap_or(0.0));
                                    play_gains = Some([gain * l, gain * ri]);
                                    play_frame = Some(f);
                                } else {
                                    r.push_event(RoomEvent::Audio(p.peer, f));
                                }
                            }
                        }
                    }
                    DATA if r.blocked.contains(&p.peer) => {}
                    DATA => {
                        if let Some(rest) = p.data.get(1..) {
                            r.push_event(RoomEvent::Data(p.peer, rest.to_vec()));
                        }
                    }
                    _ => {}
                }
            }
            if let Some(dec_lock) = pending_dec {
                let decoded = {
                    let mut dec = crate::sys::lock(&dec_lock);
                    dec.decode(p.peer, &p.data)
                };
                if let Some(f) = decoded {
                    let mut s = crate::sys::lock(&S);
                    if let Some(r) = s.rooms.get_mut(room)
                        && r.members.contains(&p.peer)
                        && r.hears(p.peer)
                        && !player_muted(p.peer)
                    {
                        if r.heard.insert(p.peer, Instant::now()).is_none() {
                            r.push_event(RoomEvent::Speaking(p.peer, true));
                        }
                        if r.device_out && !r.no_play.contains(&p.peer) {
                            let gain =
                                r.volume_out * r.peer_volume.get(&p.peer).copied().unwrap_or(1.0);
                            let [l, ri] =
                                pan_gains(r.peer_pan.get(&p.peer).copied().unwrap_or(0.0));
                            play_gains = Some([gain * l, gain * ri]);
                            play_frame = Some(f);
                        } else {
                            r.push_event(RoomEvent::Audio(p.peer, f));
                        }
                    }
                }
            }
            if let (Some(f), Some(gains)) = (play_frame, play_gains) {
                devices::play(room, p.peer, &f, gains);
                deferred_audio.push((p.socket, p.peer, f));
                continue;
            }
            if left {
                devices::drop_room_peer(room, p.peer);
            }
            if reply {
                send_sock(lan, p.peer, &p.socket, CH_CTRL, &[HERE], true);
            }
        }
    }
    let now = Instant::now();
    let mut s = crate::sys::lock(&S);
    flush_deferred_audio(&mut s, deferred_audio);
    for r in s.rooms.values_mut() {
        if r.heard.is_empty() {
            continue;
        }
        let events = &mut r.events;
        r.heard.retain(|&p, t| {
            if now.duration_since(*t) > SPEAKING_HOLD {
                if events.len() >= EVENTS_MAX {
                    events.pop_front();
                }
                events.push_back(RoomEvent::Speaking(p, false));
                false
            } else {
                true
            }
        });
    }
}

/// The room's events since the last call, oldest first.
pub fn take(room: &str) -> Vec<RoomEvent> {
    with_room(room, |r| r.events.drain(..).collect()).unwrap_or_default()
}

#[cfg(test)]
mod idle_wait_tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn park_while_unwanted_runs_idle_hook_once_and_wakes_immediately() {
        let wake = Arc::new(devices::WakeSignal::new("test.park_while_unwanted"));
        let want = Arc::new(AtomicBool::new(false));
        let clears = Arc::new(AtomicUsize::new(0));
        let w = Arc::clone(&wake);
        let flag = Arc::clone(&want);
        let c = Arc::clone(&clears);
        let waiter = std::thread::spawn(move || {
            devices::park_while_unwanted(&flag, &w, || {
                c.fetch_add(1, Ordering::Relaxed);
            });
        });

        // Stays parked when `want` remains false without re-running the idle hook.
        std::thread::sleep(Duration::from_millis(25));
        assert_eq!(clears.load(Ordering::Relaxed), 1);
        // Unrelated notify while still false must keep parking.
        wake.notify();
        std::thread::sleep(Duration::from_millis(15));
        assert_eq!(clears.load(Ordering::Relaxed), 1);

        let start = Instant::now();
        want.store(true, Ordering::Relaxed);
        wake.notify();
        assert!(waiter.join().is_ok());
        assert!(
            start.elapsed() < Duration::from_millis(100),
            "expected immediate wakeup when want flips true"
        );
        assert_eq!(clears.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn flush_deferred_audio_preserves_fifo_order() {
        let mut st = State::default();
        let peer = PeerId([7; 16]);
        let sock: std::sync::Arc<str> = std::sync::Arc::from(socket("r"));
        let mut room = Room::new(std::sync::Arc::clone(&sock), false, false);
        room.members.insert(peer);
        st.rooms.insert("r".to_string(), room);
        let mut deferred = vec![
            (
                std::sync::Arc::clone(&sock),
                peer,
                Frame {
                    rate: 48_000,
                    channels: 1,
                    samples: vec![1i16],
                },
            ),
            (
                sock,
                peer,
                Frame {
                    rate: 48_000,
                    channels: 1,
                    samples: vec![2i16],
                },
            ),
        ];
        flush_deferred_audio(&mut st, &mut deferred);
        assert!(deferred.is_empty());
        let events: Vec<i16> = st
            .rooms
            .get_mut("r")
            .map(|r| {
                r.events
                    .drain(..)
                    .filter_map(|e| match e {
                        RoomEvent::Audio(_, f) => f.samples.first().copied(),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        assert_eq!(events, vec![1, 2]);
    }
}
