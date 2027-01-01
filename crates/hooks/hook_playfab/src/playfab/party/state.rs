use super::endpoints::publish_endpoint;
use super::*;

impl State {
    /// An array for a Get* function to hand out, valid until the next
    /// PartyStartProcessingStateChanges (an earlier array stays valid when a later call
    /// of the same kind returns a different one). One with the same items is reused, so
    /// a game polling between batches doesn't pile up copies.
    pub(super) fn list(&mut self, items: Vec<usize>) -> (u32, usize) {
        let n = items.len() as u32;
        if items.is_empty() {
            return (0, 0);
        }
        let i = match self.lists.iter().position(|v| *v == items) {
            Some(i) => i,
            None => {
                self.lists.push(items);
                self.lists.len() - 1
            }
        };
        let ptr = self.lists.get(i).map_or(0, |v| v.as_ptr() as usize);
        (n, ptr)
    }

    /// Hands the queued changes to the game as a new batch: (count, array).
    pub(super) fn start_batch(&mut self) -> (u32, usize) {
        // Get* arrays are only promised until now.
        self.lists.clear();
        if self.queue.is_empty() {
            return (0, 0);
        }
        let changes = std::mem::take(&mut self.queue);
        let has_non_message = std::mem::take(&mut self.queue_has_non_message);
        // Handles destroyed by changes queued from here on (say, a leave the game asks for
        // while handling this batch) stay valid until the game has seen those changes.
        let forget = std::mem::take(&mut self.forget);
        if self.in_flight.len() >= MAX_BATCHES
            && let Some(old) = self.in_flight.pop_front()
        {
            if !self.batches_dropped {
                self.batches_dropped = true;
                log!(
                    "party-lan: the game holds {MAX_BATCHES} state change batches it hasn't finished; letting the oldest go ({} changes not returned)",
                    old.changes.len()
                );
            }
            self.forget_now(old.forget);
        }
        let ptrs: Vec<usize> = changes.iter().map(|c| c.ptr).collect();
        let n = ptrs.len() as u32;
        let p = ptrs.as_ptr() as usize;
        self.in_flight.push_back(Batch {
            _ptrs: ptrs,
            changes,
            forget,
            has_non_message,
        });
        (n, p)
    }

    /// The game returned `changes` (pointers from the batches it got). Each is freed;
    /// ones it never got, or returns twice, are ignored. Once a batch, and every batch
    /// before it, has been returned in full, the handles its changes destroyed go.
    pub(super) fn finish_batch(&mut self, changes: &[usize]) {
        for &c in changes {
            for b in self.in_flight.iter_mut() {
                if let Some(i) = b.changes.iter().position(|x| x.ptr == c) {
                    b.changes.swap_remove(i);
                    break;
                }
            }
        }
        while self.in_flight.front().is_some_and(|b| b.changes.is_empty()) {
            if let Some(b) = self.in_flight.pop_front() {
                self.forget_now(b.forget);
            }
        }
    }

    /// Changes the game holds now.
    pub(super) fn held(&self) -> usize {
        self.in_flight.iter().map(|b| b.changes.len()).sum()
    }

    pub(super) fn forget_now(&mut self, handles: Vec<usize>) {
        for h in handles {
            self.endpoints.remove(&h);
            self.devices.remove(&h);
            self.networks.remove(&h);
            self.invitations.remove(&h);
            self.contexts.remove(&h);
            if self.chats.remove(&h).is_some() {
                self.chat_order.retain(|c| *c != h);
            }
            self.streams.remove(&h);
            self.users.remove(&h);
        }
    }

    /// Queues the data-buffers-returned change for a DontCopyDataBuffers send: PeerParty
    /// copied the buffers while sending, so the game gets them straight back. The change
    /// points at a copy of the game's buffer array (the same buffers, as Party does).
    pub(super) fn buffers_returned(
        &mut self,
        network: usize,
        sender: usize,
        buffers: &[DataBuffer],
        message_id: usize,
    ) {
        // PARTY_DATA_BUFFER is a pointer and a u32, padded to two pointers.
        let ptrs: Vec<usize> = buffers
            .iter()
            .flat_map(|b| [b.buffer, b.len as usize])
            .collect();
        let count = buffers.len() as u32;
        self.push_with(
            DataBuffersReturned {
                ty: DATA_BUFFERS_RETURNED,
                network,
                sender,
                buffer_count: count,
                buffers: 0,
                message_id,
            },
            Vec::new(),
            ptrs,
            None,
            |c, _, p, _| c.buffers = if count == 0 { 0 } else { p },
        );
    }

    /// The messages waiting for endpoints, for another try (each goes back if it still
    /// has to wait).
    pub(super) fn take_early(&mut self) -> VecDeque<(Packet, Instant)> {
        self.early_from.clear();
        std::mem::take(&mut self.early)
    }

    /// The live network with this id: one left (its handle waiting out its batch) isn't,
    /// so connecting again makes a new one and a late answer doesn't revive the old.
    pub(super) fn network_of_guid(&self, guid: &str) -> Option<usize> {
        self.networks
            .iter()
            .find(|(h, n)| n.guid == guid && !self.forgotten(**h))
            .map(|(h, _)| *h)
    }

    pub(super) fn device_for(&mut self, peer: PeerId) -> (usize, bool) {
        // A device already destroyed (forgotten at the end of a batch) isn't reused.
        let found = self
            .devices
            .iter()
            .find(|(h, d)| d.peer == Some(peer) && !self.forgotten(**h))
            .map(|(h, _)| *h);
        if let Some(h) = found {
            return (h, false);
        }
        let h = handle();
        self.devices.insert(h, Device { peer: Some(peer) });
        (h, true)
    }

    /// Brings a network's remote devices, endpoints and chat controls in line with its
    /// LAN lobby. Remote endpoints show once our own endpoint exists (and are left as
    /// they are while it doesn't); remote chat controls show once the game has made a
    /// chat control of its own and authenticated on the network. Per player the order
    /// is device created/joined, endpoint created, chat control created/joined, and
    /// the reverse when they go; without chat that's exactly the order from before.
    pub(super) fn reconcile(&mut self, lan: &Lan, net: usize) {
        let Some(n) = self.networks.get(&net) else {
            return;
        };
        if !n.connected {
            return;
        }
        // Nothing of the others before our user is in, as Party shows them.
        let show_eps = n.local_endpoint.is_some() && signed_in(n);
        let show_chats = self.chat_used && signed_in(n);
        if !show_eps && !show_chats {
            return;
        }
        let me = lan.me();
        let text_of = |attrs: &[Attr], key: &str| {
            peerparty_core::find_attr(attrs, key).map(|a| a.value.text())
        };
        type Wanted = (
            PeerId,
            Option<String>,
            Option<(String, String)>,
            Option<u16>,
        );
        let members: Vec<Wanted> = lan
            .lobby(&n.guid)
            .map(|l| {
                l.members
                    .iter()
                    // Only those the owner let in (auth.rs), whatever else they publish.
                    .filter(|m| m.id != me && auth::admitted(&l, m.id))
                    .map(|m| {
                        let chat = text_of(&m.attrs, chat::CHAT_KEY).map(|e| {
                            (
                                e,
                                text_of(&m.attrs, chat::CHAT_LANGUAGE_KEY).unwrap_or_default(),
                            )
                        });
                        let uid = peerparty_core::find_attr(&m.attrs, UID_KEY)
                            .and_then(|a| a.value.text().parse::<u16>().ok());
                        (m.id, text_of(&m.attrs, ENTITY_KEY), chat, uid)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let ep_of = |s: &State, peer: PeerId| {
            s.networks
                .get(&net)?
                .remote
                .iter()
                .copied()
                .find(|e| s.endpoints.get(e).is_some_and(|x| x.peer == Some(peer)))
        };
        let chat_of = |s: &State, peer: PeerId| {
            s.networks
                .get(&net)?
                .chats
                .iter()
                .copied()
                .find(|c| s.chats.get(c).is_some_and(|x| x.peer == Some(peer)))
        };
        // Who went (or took their endpoint or chat control away).
        let shown = n.devices.clone();
        for (device, peer) in shown {
            let m = members.iter().find(|m| m.0 == peer);
            let ep = ep_of(self, peer);
            let chat = chat_of(self, peer);
            let want_ep = if show_eps {
                m.is_some_and(|m| m.1.is_some())
            } else {
                ep.is_some()
            };
            let announced = m.and_then(|m| m.2.as_ref());
            let want_chat = if show_chats {
                announced.is_some()
            } else {
                chat.is_some()
            };
            if let Some(ep) = ep.filter(|_| !want_ep) {
                self.drop_endpoint(net, ep, REASON_DISCONNECTED);
            }
            if let Some(c) = chat {
                // A different entity means they replaced their chat control.
                let replaced = show_chats
                    && announced.is_some_and(|(e, _)| self.chats.get(&c).is_some_and(|x| !x.is(e)));
                if !want_chat || replaced {
                    self.remote_chat_left(net, c, REASON_DISCONNECTED);
                }
            }
            if !want_ep && !want_chat {
                self.device_left(net, device, REASON_DISCONNECTED);
            }
        }
        // Who came.
        for (peer, ep_entity, chat, published_uid) in members {
            let want_ep = show_eps && ep_entity.is_some();
            let want_chat = show_chats && chat.is_some();
            if !want_ep && !want_chat {
                continue;
            }
            let shown = self
                .networks
                .get(&net)
                .and_then(|n| n.devices.iter().find(|d| d.1 == peer).map(|d| d.0));
            let device = match shown {
                Some(d) => d,
                None => {
                    let (device, fresh) = self.device_for(peer);
                    if fresh {
                        self.push(DeviceOnly {
                            ty: REMOTE_DEVICE_CREATED,
                            device,
                        });
                    }
                    self.push(DeviceJoined {
                        ty: REMOTE_DEVICE_JOINED_NETWORK,
                        device,
                        network: net,
                    });
                    if let Some(n) = self.networks.get_mut(&net) {
                        n.devices.push((device, peer));
                    }
                    device
                }
            };
            // With PeerParty's PlayFab, a player's entity is the one their id gives
            // (pfmp.rs `member_entity`): an endpoint can't claim another player's.
            let ep_entity = ep_entity.map(|e| {
                if crate::https::serving() {
                    crate::playfab::common::entity_of(peer)
                } else {
                    e
                }
            });
            if let Some(entity) = ep_entity.filter(|_| want_ep && ep_of(self, peer).is_none()) {
                let ep = handle();
                let uid = published_uid.unwrap_or_else(|| uid_of(peer));
                self.endpoints.insert(
                    ep,
                    Endpoint {
                        network: net,
                        peer: Some(peer),
                        entity: cstring(&entity),
                        uid,
                        device,
                        user: 0,
                    },
                );
                if let Some(n) = self.networks.get_mut(&net) {
                    n.remote.push(ep);
                }
                self.push(EndpointCreated {
                    ty: ENDPOINT_CREATED,
                    network: net,
                    endpoint: ep,
                });
                log!(
                    "party-lan {entity} joined network {}",
                    self.networks.get(&net).map_or("", |n| n.guid.as_str())
                );
            }
            if let Some((entity, language)) =
                chat.filter(|_| want_chat && chat_of(self, peer).is_none())
            {
                let (c, fresh) = self.remote_chat_for(peer, &entity, &language, device);
                if fresh {
                    self.remote_chat_created(c);
                }
                if let Some(n) = self.networks.get_mut(&net) {
                    n.chats.push(c);
                }
                self.chat_joined(net, c);
                log!(
                    "party-lan chat control {entity} ({language}) joined network {}",
                    self.networks.get(&net).map_or("", |n| n.guid.as_str())
                );
                self.apply_audio(net);
            }
        }
    }

    pub(super) fn drop_endpoint(&mut self, net: usize, ep: usize, reason: u32) {
        let Some(e) = self.endpoints.get(&ep) else {
            return;
        };
        log!("party-lan {} left", e.entity.to_string_lossy());
        if let Some(n) = self.networks.get_mut(&net) {
            n.remote.retain(|x| *x != ep);
        }
        self.push(EndpointDestroyed {
            ty: ENDPOINT_DESTROYED,
            network: net,
            endpoint: ep,
            reason,
            detail: 0,
        });
        self.forget.push(ep);
    }

    /// A remote device left `net`; it's destroyed once no network shows it.
    pub(super) fn device_left(&mut self, net: usize, device: usize, reason: u32) {
        if let Some(n) = self.networks.get_mut(&net) {
            n.devices.retain(|d| d.0 != device);
        }
        self.push(DeviceLeft {
            ty: REMOTE_DEVICE_LEFT_NETWORK,
            reason,
            detail: 0,
            device,
            network: net,
        });
        let still_used = self
            .networks
            .iter()
            .any(|(h, n)| !self.forgotten(*h) && n.devices.iter().any(|d| d.0 == device));
        if !still_used {
            self.push(DeviceOnly {
                ty: REMOTE_DEVICE_DESTROYED,
                device,
            });
            self.forget.push(device);
        }
    }

    /// Everything of one player's in `net`: endpoint, chat control, device.
    pub(super) fn drop_peer(&mut self, net: usize, device: usize, peer: PeerId, reason: u32) {
        let Some(n) = self.networks.get(&net) else {
            return;
        };
        let ep = n
            .remote
            .iter()
            .copied()
            .find(|e| self.endpoints.get(e).is_some_and(|x| x.peer == Some(peer)));
        let chat = n
            .chats
            .iter()
            .copied()
            .find(|c| self.chats.get(c).is_some_and(|x| x.peer == Some(peer)));
        if let Some(ep) = ep {
            self.drop_endpoint(net, ep, reason);
        }
        if let Some(c) = chat {
            self.remote_chat_left(net, c, reason);
        }
        self.device_left(net, device, reason);
    }
    /// Tears a network down for the game: endpoints, then (for a requested leave)
    /// leave completed, then network destroyed.
    pub(super) fn end_network(
        &mut self,
        lan: &Lan,
        net: usize,
        reason: u32,
        async_id: Option<usize>,
    ) {
        let Some(n) = self.networks.get(&net) else {
            return;
        };
        let guid = n.guid.clone();
        let devices = n.devices.clone();
        for (device, peer) in devices {
            self.drop_peer(net, device, peer, reason);
        }
        let stray = self
            .networks
            .get(&net)
            .map(|n| n.remote.clone())
            .unwrap_or_default();
        for ep in stray {
            self.drop_endpoint(net, ep, reason);
        }
        // A pending auth or held endpoint was never completed: fail them before tearing down.
        let cancel_code = if async_id.is_some() {
            LEAVE_NETWORK_CALLED
        } else {
            CANCELED_BY_TITLE
        };
        if let Some(p) = self.networks.get_mut(&net).and_then(|n| n.auth.take()) {
            self.auth_done(lan, net, p, cancel_code);
        }
        if self
            .networks
            .get(&net)
            .is_some_and(|n| n.held_endpoint.is_some())
        {
            self.release_endpoint(Some(lan), net, cancel_code);
        }
        if let Some(ep) = self
            .networks
            .get_mut(&net)
            .and_then(|n| n.local_endpoint.take())
        {
            self.push(EndpointDestroyed {
                ty: ENDPOINT_DESTROYED,
                network: net,
                endpoint: ep,
                reason,
                detail: 0,
            });
            self.forget.push(ep);
        }
        self.chats_network_ended(lan, net, reason);
        if let Some(async_id) = async_id {
            self.push(LeaveCompleted {
                ty: LEAVE_NETWORK_COMPLETED,
                result: SUCCEEDED,
                detail: 0,
                network: net,
                async_id,
            });
        }
        self.push(NetworkDestroyed {
            ty: NETWORK_DESTROYED,
            reason,
            detail: 0,
            network: net,
        });
        self.forget.push(net);
        let invites = self
            .networks
            .get(&net)
            .map(|n| n.invitations.clone())
            .unwrap_or_default();
        self.forget.extend(invites);
        if let Some(n) = self.networks.get_mut(&net) {
            n.connected = false;
        }
        // The last one out: the network is gone, and so is its descriptor from our lobbies.
        let alone = lan
            .lobby(&guid)
            .is_none_or(|l| l.members.iter().all(|m| m.id == lan.me()));
        let _ = lan.leave(&guid);
        if alone {
            let n = crate::playfab::mp::forget_value(lan, &format!("{DESCRIPTOR_PREFIX}{guid}"));
            if n > 0 {
                log!(
                    "party-lan network {guid} is gone: its descriptor is off {n} lobby propert{} of ours",
                    if n == 1 { "y" } else { "ies" }
                );
            }
        }
        lan.close_socket(&format!("{SOCKET_PREFIX}{guid}"));
        log!("party-lan left network {guid}");
        self.log_traffic("left a network");
    }

    /// The invitation our user got in with, listed in the network as its creator's
    /// member attribute has it (auth.rs), unless it is there already.
    pub(super) fn add_joined_invitation(&mut self, lan: &Lan, net: usize, id: &str) {
        let Some(n) = self.networks.get(&net) else {
            return;
        };
        if id.is_empty()
            || n.invitations
                .iter()
                .any(|h| self.invitations.get(h).is_some_and(|i| i.id == id))
        {
            return;
        }
        let made = lan.lobby(&n.guid).and_then(|l| auth::live(&l, id));
        let (creator, entities, revocability) = match made {
            Some(m) => (
                if crate::https::serving() {
                    crate::playfab::common::entity_of(m.creator)
                } else {
                    String::new()
                },
                m.entities,
                m.revocability,
            ),
            None => (String::new(), Vec::new(), 0),
        };
        self.add_invitation(net, id, &creator, &entities, revocability);
    }

    pub(super) fn add_invitation(
        &mut self,
        net: usize,
        id: &str,
        creator: &str,
        entities: &[String],
        revocability: u32,
    ) -> usize {
        let id_c = cstring(id);
        let h = handle();
        let names: Vec<CString> = entities.iter().map(|e| cstring(e)).collect();
        let ptrs: Vec<usize> = names.iter().map(|c| c.as_ptr() as usize).collect();
        let config = Box::new(InvitationConfig {
            identifier: id_c.as_ptr() as usize,
            revocability,
            entity_count: ptrs.len() as u32,
            entity_ids: if ptrs.is_empty() {
                0
            } else {
                ptrs.as_ptr() as usize
            },
        });
        self.invitations.insert(
            h,
            Invitation {
                network: net,
                id: id.to_string(),
                _id: id_c,
                seen: false,
                creator: cstring(creator),
                config,
                _entities: (names, ptrs),
            },
        );
        if let Some(n) = self.networks.get_mut(&net) {
            n.invitations.push(h);
        }
        h
    }
}

// ---- LAN events and packets -> state changes ----

pub(super) fn local_departure_reason(
    me: PeerId,
    member: PeerId,
    status: MemberStatus,
) -> Option<u32> {
    if member != me {
        return None;
    }
    match status {
        MemberStatus::Kicked => Some(REASON_KICKED),
        MemberStatus::Closed | MemberStatus::Left | MemberStatus::Disconnected => {
            Some(REASON_DISCONNECTED)
        }
        _ => None,
    }
}

pub(super) fn pump(s: &mut State) {
    let Some(lan) = net::lan() else { return };
    // Messages first, then this tick's lobby changes: a player's last message (a game's
    // disconnect, sent just before it leaves) reaches the game while its endpoint is
    // still shown, as Party delivers a peer's messages before its endpoint goes.
    // Messages that waited for an endpoint go before new ones, so each peer's reach the
    // game in the order they were sent.
    let started = Instant::now();
    let mut todo = s.take_early();
    const BATCH_LIMIT: usize = 256;
    let mut batch = Vec::new();
    loop {
        batch.clear();
        if lan.receive_batch_where_channel(
            BATCH_LIMIT,
            |_, sock| sock.starts_with(SOCKET_PREFIX),
            &mut batch,
        ) == 0
        {
            break;
        }
        let came = Instant::now();
        for p in batch.drain(..) {
            todo.push_back((p, came));
        }
    }
    let mut reconciled = Vec::new();
    let mut reconcile = |s: &mut State, net: usize| s.reconcile(lan, net);
    for (p, came) in todo {
        receive(s, &mut reconcile, p, came, came < started, &mut reconciled);
    }
    for ev in net::take(Front::Party) {
        if s.chat_used {
            // Voice rooms' channels, and players leaving them.
            crate::voice::on_event(lan, &ev);
        }
        match ev {
            Event::JoinDone { lobby, result } => {
                let Some(h) = s.network_of_guid(&lobby) else {
                    continue;
                };
                let Some((is_connected, descriptor, async_id)) = s
                    .networks
                    .get(&h)
                    .map(|n| (n.connected, n.descriptor, n.connect_async))
                else {
                    continue;
                };
                if is_connected {
                    continue;
                }
                if result == JoinResult::Ok {
                    if let Some(n) = s.networks.get_mut(&h) {
                        n.connected = true;
                    }
                    log!("party-lan connected to network {lobby}");
                    connected(s, h, descriptor, async_id);
                    publish_endpoint(s, lan, h);
                    s.reconcile(lan, h);
                    s.chats_network_connected(lan, h);
                } else if result == JoinResult::Full {
                    log!("party-lan could not join network {lobby}: {result:?}");
                    connect_failed(s, lan, h, NETWORK_NOT_JOINABLE);
                } else {
                    log!(
                        "party-lan could not join network {lobby}: {result:?}; the game is told in {}s",
                        GONE_WAIT.as_secs()
                    );
                    s.gone.push((h, Instant::now() + GONE_WAIT));
                }
            }
            Event::MemberStatus {
                lobby,
                member,
                status,
            } => {
                let Some(h) = s.network_of_guid(&lobby) else {
                    continue;
                };
                if let Some(reason) = local_departure_reason(lan.me(), member, status) {
                    if s.networks.get(&h).is_some_and(|n| n.connected) {
                        s.end_network(lan, h, reason, None);
                    }
                } else {
                    s.reconcile(lan, h);
                }
            }
            Event::LobbyUpdated { lobby } | Event::MemberUpdated { lobby, .. } => {
                if let Some(h) = s.network_of_guid(&lobby) {
                    // The owner's verdict on our user may be in it: judged this pump,
                    // so messages held for it wait no longer than they must.
                    if s.networks.get(&h).is_some_and(|n| n.auth.is_some()) {
                        s.auth_ticked = None;
                    }
                    s.reconcile(lan, h);
                }
            }
            Event::PeerLeft(_) => {
                let nets: Vec<usize> = s.networks.keys().copied().collect();
                for h in nets {
                    s.reconcile(lan, h);
                }
            }
            Event::ChanRequest { peer, socket } => {
                if let Some(guid) = socket.strip_prefix(SOCKET_PREFIX)
                    && s.network_of_guid(guid).is_some()
                {
                    lan.accept(peer, &socket);
                }
            }
            _ => {}
        }
    }
    if s.chat_used {
        chat::pump_chat(s, lan);
    }
    s.auth_tick(lan);
    s.gone_tick(lan, Instant::now());
    if s.traffic.last.is_none_or(|t| t.elapsed() >= TRAFFIC_EVERY) {
        s.log_traffic("so far");
    }
}

/// Hands the game one endpoint message from the LAN, or keeps it in `early` until its
/// sender's endpoint and ours are shown: a peer's first messages can beat the lobby
/// update that shows its endpoint (they come straight from it, the update through the
/// lobby's owner). Messages that wait longer than EARLY_WAIT are dropped. `reconcile`
/// brings a network in line with its lobby; `reconciled` is the networks already
/// reconciled this pump (once each is enough).
pub(super) fn receive(
    s: &mut State,
    reconcile: &mut dyn FnMut(&mut State, usize),
    p: Packet,
    came: Instant,
    waited: bool,
    reconciled: &mut Vec<usize>,
) {
    let guid = &p.socket[SOCKET_PREFIX.len()..];
    let Some(net) = s.network_of_guid(guid) else {
        s.drop_message(&p, "its network is gone");
        return;
    };
    // Behind an earlier message from the same peer that's still waiting: it waits too.
    let behind = s.early_from.contains(&(p.peer, net));
    let find = |s: &State| {
        s.networks
            .get(&net)?
            .remote
            .iter()
            .copied()
            .find(|e| s.endpoints.get(e).is_some_and(|ep| ep.peer == Some(p.peer)))
    };
    let mut sender = if behind { None } else { find(s) };
    if sender.is_none() && !behind && !reconciled.contains(&net) {
        reconciled.push(net);
        reconcile(s, net);
        sender = find(s);
    }
    // Not before the game is told its user got in: a game can drop what comes before.
    let local = s
        .networks
        .get(&net)
        .filter(|n| signed_in(n))
        .and_then(|n| n.local_endpoint);
    let (Some(sender), Some(local)) = (sender, local) else {
        if came.elapsed() >= EARLY_WAIT {
            s.drop_message(&p, "no endpoint was shown for it in time");
        } else if s.early.len() >= EARLY_MAX {
            s.drop_message(&p, "too many messages are waiting for endpoints");
        } else {
            s.early_from.insert((p.peer, net));
            s.early.push_back((p, came));
        }
        return;
    };
    let Some((&flags, payload)) = p.data.split_first() else {
        s.drop_message(&p, "it was empty");
        return;
    };
    let payload_len = payload.len();
    s.traffic.received += 1;
    s.traffic.received_bytes += payload_len as u64;
    if waited {
        s.traffic.waited += 1;
    }
    trace("EndpointMessageReceived", || {
        format!(
            "from={} bytes={payload_len} options={flags:#x} waited={waited}",
            p.peer
        )
    });
    let size = payload_len as u32;
    let ordered = p.ordered;
    s.push_message_received(
        MessageReceived {
            ty: ENDPOINT_MESSAGE_RECEIVED,
            network: net,
            sender,
            receiver_count: 1,
            receivers: 0,
            options: received_options(ordered, flags),
            size,
            buffer: 0,
        },
        p.data,
        local,
    );
}

/// The delivery options the game is told a message came with. Party reports how it was
/// delivered, which can add to what the sender asked for but never takes away: one that
/// came over the connection's stream was guaranteed and sequential; a datagram was
/// neither (senders only send datagrams for messages that asked for neither).
/// RequiredFragmentation is never set: PeerParty doesn't fragment messages as Party does.
pub(super) fn received_options(ordered: bool, requested: u8) -> u32 {
    if ordered {
        SEND_GUARANTEED | SEND_SEQUENTIAL
    } else {
        u32::from(requested) & (SEND_GUARANTEED | SEND_SEQUENTIAL)
    }
}

/// Connected to a network: the game hears it, then gets its configuration.
/// A connect that won't happen: its completion with `code`, then the network goes.
impl State {
    /// Fails the connections to gone networks whose wait is over, unless the game left
    /// them meanwhile.
    pub(super) fn gone_tick(&mut self, lan: &Lan, now: Instant) {
        if !self.gone.iter().any(|(_, at)| *at <= now) {
            return;
        }
        let (due, wait): (Vec<_>, Vec<_>) = self.gone.drain(..).partition(|(_, at)| *at <= now);
        self.gone = wait;
        for (h, _) in due {
            if self.networks.get(&h).is_some_and(|n| !n.connected) && !self.forgotten(h) {
                connect_failed(self, lan, h, NETWORK_NO_LONGER_EXISTS);
            }
        }
    }
}

pub(super) fn connect_failed(s: &mut State, lan: &Lan, h: usize, code: u32) {
    let Some(n) = s.networks.get(&h) else { return };
    let (descriptor, async_id) = (n.descriptor, n.connect_async);
    s.push(ConnectCompleted {
        ty: CONNECT_TO_NETWORK_COMPLETED,
        result: code,
        detail: 0,
        descriptor,
        async_id,
        network: h,
    });
    if let Some(p) = s.networks.get_mut(&h).and_then(|n| n.auth.take()) {
        s.auth_done(lan, h, p, code);
    }
    s.release_endpoint(Some(lan), h, code);
    if let Some(ep) = s.networks.get_mut(&h).and_then(|n| n.local_endpoint.take()) {
        s.forget.push(ep);
    }
    s.chats_network_ended(lan, h, REASON_CREATION_FAILED);
    s.push(NetworkDestroyed {
        ty: NETWORK_DESTROYED,
        reason: REASON_CREATION_FAILED,
        detail: 0,
        network: h,
    });
    s.forget.push(h);
}

pub(super) fn connected(s: &mut State, net: usize, descriptor: Descriptor, async_id: usize) {
    s.push(ConnectCompleted {
        ty: CONNECT_TO_NETWORK_COMPLETED,
        result: SUCCEEDED,
        detail: 0,
        descriptor,
        async_id,
        network: net,
    });
    let Some(config) = s
        .networks
        .get(&net)
        .map(|n| &*n.config as *const NetConfig as usize)
    else {
        return;
    };
    s.push(ConfigMadeAvailable {
        ty: NETWORK_CONFIGURATION_MADE_AVAILABLE,
        network: net,
        config,
    });
}
