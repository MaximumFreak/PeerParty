use super::*;

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `invitation` is non-null, it must point to a readable NUL-terminated C string.
    pub(super) unsafe extern "system" fn party_network_authenticate(
        net: usize,
        user: usize,
        invitation: *const c_char,
        async_id: usize,
    ) -> u32 {
        let Some(lan) = net::lan() else {
            return E_UNSUPPORTED;
        };
        // SAFETY: Caller guarantees `invitation` is a readable C string if non-null.
        let invitation = unsafe { text(invitation) };
        let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        if s.forgotten(net) {
            return E_NETWORK_GONE;
        }
        let entity = s.users.get(&user).map(|u| u.entity.to_string_lossy().to_string()).unwrap_or_else(crate::playfab::common::entity_id);
        let Some(n) = s.networks.get_mut(&net) else {
            return E_BAD_HANDLE;
        };
        if n.auth.is_some() {
            return E_BAD_ARG;
        }
        n.user = user;
        n.auth = Some(auth::Pending { user, entity, invitation: invitation.clone(), async_id, until: Instant::now() + auth::AUTH_WAIT, published: false });
        // The invitation is listed once it lets the user in (auth.rs's `auth_done`).
        // The owner's verdict comes later (auth.rs); ours, as the owner, at once.
        s.auth_ticked = None;
        s.auth_tick(lan);
        OK
    }
}

impl State {
    pub(super) fn remove_local_user(
        &mut self,
        lan: Option<&Lan>,
        net: usize,
        user: usize,
        async_id: usize,
    ) -> Result<(String, bool), u32> {
        if self.forgotten(net) {
            return Err(E_NETWORK_GONE);
        }
        let Some(n) = self.networks.get_mut(&net) else {
            return Err(E_BAD_HANDLE);
        };
        let guid = n.guid.clone();
        let removed_user = n.user == user || user == 0;
        if removed_user {
            n.user = 0;
        }
        let pending = n.auth.take_if(|p| p.user == user || user == 0);
        if let Some(p) = &pending {
            self.push_with(
                AuthenticateCompleted {
                    ty: AUTHENTICATE_LOCAL_USER_COMPLETED,
                    result: CANCELED_BY_TITLE,
                    detail: 0,
                    network: net,
                    user: p.user,
                    invitation: 0,
                    async_id: p.async_id,
                },
                Vec::new(),
                Vec::new(),
                Some(cstring(&p.invitation)),
                |c, _, _, t| c.invitation = t,
            );
        }
        if removed_user {
            self.release_endpoint(lan, net, CANCELED_BY_TITLE);
        }
        self.push(LocalUserRemoved {
            ty: LOCAL_USER_REMOVED,
            network: net,
            user,
            reason: 0,
        });
        self.push(RemoveLocalUserCompleted {
            ty: REMOVE_LOCAL_USER_COMPLETED,
            result: SUCCEEDED,
            detail: 0,
            network: net,
            user,
            async_id,
        });
        Ok((guid, pending.is_some()))
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) extern "system" fn party_network_remove_local_user(net: usize, user: usize, async_id: usize) -> u32 {
        let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        let (guid, had_pending) = match s.remove_local_user(net::lan(), net, user, async_id) {
            Ok(v) => v,
            Err(code) => return code,
        };
        drop(s);
        if had_pending && let Some(lan) = net::lan() {
            let _ = lan.update(&guid, None, &[], &[auth::AUTH_KEY.to_string()]);
        }
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `usize`.
    pub(super) unsafe extern "system" fn party_network_create_endpoint(
        net: usize,
        user: usize,
        _property_count: u32,
        _keys: usize,
        _values: usize,
        async_id: usize,
        out: *mut usize,
    ) -> u32 {
        let Some(lan) = net::lan() else {
            return E_UNSUPPORTED;
        };
        let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        if s.forgotten(net) {
            return E_NETWORK_GONE;
        }
        let Some(n) = s.networks.get(&net) else {
            return E_BAD_HANDLE;
        };
        let guid = n.guid.clone();
        if let Some(ep) = n.local_endpoint {
            // SAFETY: Caller guarantees `out` is valid for writes if non-null.
            unsafe { put(out, ep) };
            return OK;
        }
        let entity = s
            .users
            .get(&user)
            .map(|u| u.entity.to_string_lossy().to_string())
            .unwrap_or_else(crate::playfab::common::entity_id);
        let ep = handle();
        let device = s.local_device;
        let taken: Vec<u16> = {
            let mut t: Vec<u16> = published_uids(lan, &guid).into_iter().filter(|(p, _)| *p != lan.me()).map(|(_, u)| u).collect();
            // Members that published none show their id's.
            if let Some(l) = lan.lobby(&guid) {
                t.extend(l.members.iter().filter(|m| m.id != lan.me() && peerparty_core::find_attr(&m.attrs, UID_KEY).is_none()).map(|m| uid_of(m.id)));
            }
            t
        };
        let uid = choose_uid(lan.me(), &taken);
        s.endpoints.insert(
            ep,
            Endpoint {
                network: net,
                peer: None,
                entity: cstring(&entity),
                uid,
                device,
                user,
            },
        );
        if let Some(n) = s.networks.get_mut(&net) {
            n.local_endpoint = Some(ep);
        }
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { put(out, ep) };
        if s.networks.get(&net).is_some_and(signed_in) {
            s.endpoint_done(Some(lan), net, ep, user, async_id, SUCCEEDED);
        } else if let Some(n) = s.networks.get_mut(&net) {
            n.held_endpoint = Some((user, async_id));
        }
        // A game may create its endpoint right after asking to connect, before the join is
        // through: the others are told of it once it is (`JoinDone`).
        if s.networks.get(&net).is_some_and(|n| n.connected) {
            publish_endpoint(&s, lan, net);
        }
        log!("party-lan endpoint {entity} on network {guid}");
        s.reconcile(lan, net);
        OK
    }
}

impl State {
    /// Tells the game how creating our endpoint `ep` went. Failed, it's forgotten once
    /// the game returns this batch and unpublished from the LAN lobby.
    pub(super) fn endpoint_done(
        &mut self,
        lan: Option<&Lan>,
        net: usize,
        ep: usize,
        user: usize,
        async_id: usize,
        result: u32,
    ) {
        self.push(CreateEndpointCompleted {
            ty: CREATE_ENDPOINT_COMPLETED,
            result,
            detail: 0,
            network: net,
            user,
            async_id,
            endpoint: ep,
        });
        if result == SUCCEEDED {
            self.push(EndpointCreated {
                ty: ENDPOINT_CREATED,
                network: net,
                endpoint: ep,
            });
        } else {
            self.forget.push(ep);
            let guid = self.networks.get_mut(&net).map(|n| {
                n.local_endpoint = None;
                n.guid.clone()
            });
            if let (Some(lan), Some(guid)) = (lan, guid) {
                let _ = lan.update(
                    &guid,
                    None,
                    &[],
                    &[ENTITY_KEY.to_string(), UID_KEY.to_string()],
                );
            }
        }
    }

    /// Our user's authentication in `net` is over (`result`): an endpoint made before it
    /// is told now, after the authentication, as Party orders them.
    pub(super) fn release_endpoint(&mut self, lan: Option<&Lan>, net: usize, result: u32) {
        let Some(n) = self.networks.get_mut(&net) else {
            return;
        };
        let Some((user, async_id)) = n.held_endpoint.take() else {
            return;
        };
        let Some(ep) = n.local_endpoint else { return };
        self.endpoint_done(lan, net, ep, user, async_id, result);
    }
}

/// Shows the network's other members our endpoint: without it they drop what it sends.
pub(super) fn publish_endpoint(s: &State, lan: &Lan, net: usize) {
    let Some(n) = s.networks.get(&net) else {
        return;
    };
    let Some(ep) = n.local_endpoint.and_then(|ep| s.endpoints.get(&ep)) else {
        return;
    };
    let attr = Attr {
        key: ENTITY_KEY.into(),
        value: Value::Str(ep.entity.to_string_lossy().into_owned()),
        public: true,
    };
    let uid_attr = Attr {
        key: UID_KEY.into(),
        value: Value::Str(ep.uid.to_string()),
        public: true,
    };
    if let Err(e) = lan.update(&n.guid, None, &[uid_attr, attr], &[]) {
        log!("party-lan endpoint on {}: {e:?}", n.guid);
    }
}

impl State {
    pub(super) fn destroy_endpoint(
        &mut self,
        lan: Option<&Lan>,
        net: usize,
        ep: usize,
        async_id: usize,
    ) -> u32 {
        if self.forgotten(net) {
            return E_NETWORK_GONE;
        }
        let Some(n) = self.networks.get_mut(&net) else {
            return E_BAD_HANDLE;
        };
        if n.local_endpoint != Some(ep) {
            return E_BAD_HANDLE;
        }
        if n.held_endpoint.is_some() {
            self.release_endpoint(lan, net, CANCELED_BY_TITLE);
            self.push(DestroyEndpointCompleted {
                ty: DESTROY_ENDPOINT_COMPLETED,
                result: SUCCEEDED,
                detail: 0,
                network: net,
                endpoint: ep,
                async_id,
            });
            return OK;
        }
        n.local_endpoint = None;
        let guid = n.guid.clone();
        if let Some(lan) = lan {
            let _ = lan.update(
                &guid,
                None,
                &[],
                &[ENTITY_KEY.to_string(), UID_KEY.to_string()],
            );
        }
        self.push(DestroyEndpointCompleted {
            ty: DESTROY_ENDPOINT_COMPLETED,
            result: SUCCEEDED,
            detail: 0,
            network: net,
            endpoint: ep,
            async_id,
        });
        self.push(EndpointDestroyed {
            ty: ENDPOINT_DESTROYED,
            network: net,
            endpoint: ep,
            reason: REASON_REQUESTED,
            detail: 0,
        });
        self.forget.push(ep);
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) extern "system" fn party_network_destroy_endpoint(net: usize, ep: usize, async_id: usize) -> u32 {
        let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        s.destroy_endpoint(net::lan(), net, ep, async_id)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) extern "system" fn party_network_leave(net: usize, async_id: usize) -> u32 {
        let Some(lan) = net::lan() else {
            return E_UNSUPPORTED;
        };
        let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        if !s.networks.contains_key(&net) || s.forgotten(net) {
            return E_NETWORK_GONE;
        }
        s.end_network(lan, net, REASON_REQUESTED, Some(async_id));
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `count` or `out` is non-null, it must be valid for writing.
    pub(super) unsafe extern "system" fn party_network_get_endpoints(net: usize, count: *mut u32, out: *mut usize) -> u32 {
        let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        let Some(n) = s.networks.get(&net) else {
            return E_BAD_HANDLE;
        };
        let mut eps: Vec<usize> = n.local_endpoint.filter(|_| n.held_endpoint.is_none()).into_iter().collect();
        eps.extend(n.remote.iter().copied());
        let (c, p) = s.list(eps);
        // SAFETY: Caller guarantees `count` and `out` are valid for writes if non-null.
        unsafe {
            put(count, c);
            put(out, p);
        }
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `usize`.
    pub(super) unsafe extern "system" fn party_network_find_endpoint(net: usize, uid: u16, out: *mut usize) -> u32 {
        let s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        if !s.networks.contains_key(&net) {
            return E_BAD_HANDLE;
        }
        let found = s
            .endpoints
            .iter()
            .find(|(h, e)| e.network == net && e.uid == uid && !s.forgotten(**h))
            .map(|(h, _)| *h);
        match found {
            Some(h) => {
                // SAFETY: Caller guarantees `out` is valid for writes if non-null.
                unsafe { put(out, h) };
                OK
            }
            None => E_BAD_ARG,
        }
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `Descriptor`.
    pub(super) unsafe extern "system" fn party_network_get_descriptor(net: usize, out: *mut Descriptor) -> u32 {
        let s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        let Some(n) = s.networks.get(&net) else {
            return E_BAD_HANDLE;
        };
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { put(out, n.descriptor) };
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `usize`.
    pub(super) unsafe extern "system" fn party_network_get_configuration(net: usize, out: *mut usize) -> u32 {
        let s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        let Some(n) = s.networks.get(&net) else {
            return E_BAD_HANDLE;
        };
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { put(out, &*n.config as *const NetConfig as usize) };
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `count` or `out` is non-null, it must be valid for writing.
    pub(super) unsafe extern "system" fn party_network_get_local_users(net: usize, count: *mut u32, out: *mut usize) -> u32 {
        let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        let Some(n) = s.networks.get(&net) else {
            return E_BAD_HANDLE;
        };
        let user = n.user;
        let users: Vec<usize> = (user != 0 && !s.forgotten(user)).then_some(user).into_iter().collect();
        let (c, p) = s.list(users);
        // SAFETY: Caller guarantees `count` and `out` are valid for writes if non-null.
        unsafe {
            put(count, c);
            put(out, p);
        }
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `count` or `out` is non-null, it must be valid for writing.
    pub(super) unsafe extern "system" fn party_network_get_devices(net: usize, count: *mut u32, out: *mut usize) -> u32 {
        let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        let Some(n) = s.networks.get(&net) else {
            return E_BAD_HANDLE;
        };
        let mut devices = vec![s.local_device];
        devices.extend(n.devices.iter().map(|d| d.0));
        let (c, p) = s.list(devices);
        // SAFETY: Caller guarantees `count` and `out` are valid for writes if non-null.
        unsafe {
            put(count, c);
            put(out, p);
        }
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `count` or `out` is non-null, it must be valid for writing.
    pub(super) unsafe extern "system" fn party_network_get_invitations(net: usize, count: *mut u32, out: *mut usize) -> u32 {
        let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        let Some(n) = s.networks.get(&net) else {
            return E_BAD_HANDLE;
        };
        let invites = n.invitations.clone();
        let (c, p) = s.list(invites);
        // SAFETY: Caller guarantees `count` and `out` are valid for writes if non-null.
        unsafe {
            put(count, c);
            put(out, p);
        }
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `config` is non-null, it must point to a valid `InvitationConfig` with readable
    /// identifier/entity strings; if `out` is non-null, it must be valid for writing a `usize`.
    pub(super) unsafe extern "system" fn party_network_create_invitation(
        net: usize,
        user: usize,
        config: *const InvitationConfig,
        async_id: usize,
        out: *mut usize,
    ) -> u32 {
        let id = if config.is_null() {
            String::new()
        } else {
            // SAFETY: Caller guarantees `config` and its `identifier` string are valid when non-null.
            unsafe { text((*config).identifier as *const c_char) }
        };
        let id = if id.is_empty() { new_guid() } else { id };
        // SAFETY: Caller guarantees `config` satisfies `invitation_entities`'s contract.
        let entities = unsafe { invitation_entities(config) };
        // SAFETY: Caller guarantees `config` is valid for reads when non-null.
        let revocability = if config.is_null() { 0 } else { unsafe { (*config).revocability } };
        let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        if s.forgotten(net) {
            return E_NETWORK_GONE;
        }
        let Some(n) = s.networks.get(&net) else {
            return E_BAD_HANDLE;
        };
        // Published for the owner's checks (auth.rs): it lets in whom it names.
        if let Some(lan) = net::lan()
            && let Err(e) = lan.update(
                &n.guid,
                None,
                &[auth::invitation_attr(&id, &entities, revocability)],
                &[],
            )
        {
            log!("party-lan invitation on {}: {e:?}", n.guid);
        }
        let creator = s
            .users
            .get(&user)
            .map(|u| u.entity.to_string_lossy().to_string())
            .unwrap_or_default();
        let inv = s.add_invitation(net, &id, &creator, &entities, revocability);
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { put(out, inv) };
        s.push(CreateInvitationCompleted {
            ty: CREATE_INVITATION_COMPLETED,
            result: SUCCEEDED,
            detail: 0,
            network: net,
            user,
            async_id,
            invitation: inv,
        });
        s.push(InvitationCreated {
            ty: INVITATION_CREATED,
            network: net,
            invitation: inv,
        });
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    /// Revokes an invitation our user made, or one anyone may revoke (auth.rs).
    pub(super) extern "system" fn party_network_revoke_invitation(net: usize, user: usize, inv: usize, async_id: usize) -> u32 {
        let Some(lan) = net::lan() else {
            return E_UNSUPPORTED;
        };
        let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        if s.forgotten(net) {
            return E_NETWORK_GONE;
        }
        let Some(n) = s.networks.get(&net) else {
            return E_BAD_HANDLE;
        };
        let guid = n.guid.clone();
        let Some(i) = s.invitations.get(&inv) else {
            return E_BAD_HANDLE;
        };
        if i.network != net {
            return E_BAD_ARG;
        }
        let id = i.id.clone();
        let result = s.revoke(lan, &guid, &id);
        if result == SUCCEEDED {
            s.drop_invitation(net, inv);
        }
        s.push(RevokeInvitationCompleted {
            ty: REVOKE_INVITATION_COMPLETED,
            result,
            detail: 0,
            network: net,
            user,
            async_id,
            invitation: inv,
        });
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `u32`.
    pub(super) unsafe extern "system" fn party_network_connection_type(_0: usize, _1: usize, out: *mut u32) -> u32 {
        // PARTY_DEVICE_CONNECTION_TYPE_DIRECT_PEER_CONNECTION
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { put(out, 1) };
        OK
    }
}

/// # Safety
/// If `count > 0`, `values` must be non-null and valid for writing `count` `u64` entries.
unsafe fn zero_statistics(count: u32, values: *mut u64) -> u32 {
    // `put` skips only a null pointer, not the ones past it.
    if (values.is_null() && count > 0) || count > 1024 {
        return E_BAD_ARG;
    }
    for i in 0..count as usize {
        // SAFETY: Caller guarantees `values` holds at least `count` writable entries.
        unsafe { put(values.add(i), 0) };
    }
    OK
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `count > 0`, `values` must be non-null and valid for writing `count` `u64` entries.
    pub(super) unsafe extern "system" fn party_network_statistics(_0: usize, count: u32, _types: usize, values: *mut u64) -> u32 {
        // SAFETY: Caller guarantees `values` holds at least `count` writable entries.
        unsafe { zero_statistics(count, values) }
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `target_count > 0`, `targets` must point to `target_count` readable `usize`
    /// handles. If `buffer_count > 0`, `buffers` must point to `buffer_count` readable
    /// `DataBuffer` entries whose non-empty buffers are readable.
    pub(super) unsafe extern "system" fn party_endpoint_send(
        ep: usize,
        target_count: u32,
        targets: *const usize,
        options: u32,
        _queuing: usize,
        buffer_count: u32,
        buffers: *const DataBuffer,
        message_id: usize,
    ) -> u32 {
        let Some(lan) = net::lan() else {
            return E_UNSUPPORTED;
        };
        if (target_count > 0 && targets.is_null())
            || target_count > 1024
            || (buffer_count > 0 && buffers.is_null())
            || buffer_count > 4096
        {
            return E_BAD_ARG;
        }
        let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        // A destroyed endpoint's handle lives until the game has seen it go: it can't send.
        let Some(e) = s.endpoints.get(&ep).filter(|_| !s.forgotten(ep)) else {
            return E_BAD_HANDLE;
        };
        // Only our own endpoints send: a remote one's messages would go out as if from us.
        if e.peer.is_some() {
            log!("party-lan PartyEndpointSendMessage from a remote endpoint {ep:#x}: refused");
            return E_BAD_ARG;
        }
        let network = e.network;
        let Some(n) = s.networks.get(&network) else {
            return E_NETWORK_GONE;
        };
        enum SendTargets {
            Single(Option<PeerId>),
            Many(Vec<PeerId>),
        }
        let targets = if target_count == 0 {
            SendTargets::Many(
                n.remote
                    .iter()
                    .filter(|r| !s.forgotten(**r))
                    .filter_map(|r| s.endpoints.get(r).and_then(|x| x.peer))
                    .collect(),
            )
        } else if target_count == 1 {
            // SAFETY: Caller guarantees `targets` holds at least 1 readable handle.
            let t = unsafe { targets.read_unaligned() };
            if s.endpoints.get(&t).is_some_and(|x| x.network != network) {
                log!("party-lan PartyEndpointSendMessage to an endpoint of another network: refused");
                return E_BAD_ARG;
            }
            let peer = if !s.forgotten(t) {
                s.endpoints.get(&t).and_then(|x| x.peer)
            } else {
                None
            };
            SendTargets::Single(peer)
        } else {
            // SAFETY: Caller guarantees `targets` holds at least `target_count` readable handles.
            let Some(wanted) = (unsafe {
                crate::sys::ffi::read_unaligned_vec(targets, target_count as usize, 1024)
            }) else {
                return E_BAD_ARG;
            };
            // Every target is an endpoint of this network (Party's rule): one of another
            // network's would get this network's message.
            if wanted
                .iter()
                .any(|t| s.endpoints.get(t).is_some_and(|x| x.network != network))
            {
                log!("party-lan PartyEndpointSendMessage to an endpoint of another network: refused");
                return E_BAD_ARG;
            }
            SendTargets::Many(
                wanted
                    .iter()
                    .filter(|t| !s.forgotten(**t))
                    .filter_map(|t| s.endpoints.get(t).and_then(|x| x.peer))
                    .collect(),
            )
        };
        // SAFETY: Caller guarantees `buffers` holds at least `buffer_count` readable `DataBuffer`s.
        let Some(bufs) = (unsafe {
            crate::sys::ffi::read_unaligned_vec(buffers, buffer_count as usize, 4096)
        }) else {
            return E_BAD_ARG;
        };
        const MAX_ENDPOINT_MESSAGE_BYTES: usize = 4 * 1024 * 1024;
        let cap = bufs
            .iter()
            .fold(0usize, |acc, b| acc.saturating_add(b.len as usize))
            .min(MAX_ENDPOINT_MESSAGE_BYTES)
            .saturating_add(1);
        let mut data = Vec::with_capacity(cap);
        data.push((options & (SEND_GUARANTEED | SEND_SEQUENTIAL)) as u8);
        for b in &bufs {
            let payload_len = data.len() - 1;
            // SAFETY: Caller guarantees each `DataBuffer` slice is readable for `b.len` bytes.
            let Some(chunk) = (unsafe {
                crate::sys::ffi::bounded_bytes(
                    b.buffer as *const u8,
                    b.len as usize,
                    MAX_ENDPOINT_MESSAGE_BYTES.saturating_sub(payload_len),
                )
            }) else {
                return E_BAD_ARG;
            };
            data.extend_from_slice(chunk);
        }
        let socket = &*n.socket;
        // Sequential messages must reach each target in the order they were sent, relative
        // to all its other sequential messages, guaranteed or not. Datagrams can't keep that:
        // one sent right after a guaranteed message overtakes it (the datagram leaves at once,
        // the frame waits for the connection's writer thread), and datagrams can reorder
        // among themselves. So only messages that are neither guaranteed nor sequential go as
        // datagrams; the rest ride the connection's ordered stream. The flags byte still says
        // what the game asked for, so receivers are unchanged.
        let ordered = options & (SEND_GUARANTEED | SEND_SEQUENTIAL) != 0;
        let bytes = (data.len() - 1) as u64;
        let count = match &targets {
            SendTargets::Single(p) => u64::from(p.is_some()),
            SendTargets::Many(v) => v.len() as u64,
        };
        trace("PartyEndpointSendMessage", || {
            format!("to={count} bytes={bytes} options={options:#x} ordered={ordered}")
        });
        let mut sent = 0;
        let mut not_sent = 0;
        let mut send_one = |p: PeerId| {
            // Held counts as sent: it goes as soon as the channel opens.
            match lan.send(
                p,
                socket,
                0,
                &data,
                peerparty_core::SendOpts::reliable(ordered),
            ) {
                SendResult::Sent | SendResult::Held => sent += 1,
                SendResult::Dropped | SendResult::NoChannel => not_sent += 1,
            }
        };
        match targets {
            SendTargets::Single(Some(p)) => send_one(p),
            SendTargets::Single(None) => {}
            SendTargets::Many(peers) => {
                for p in peers {
                    send_one(p);
                }
            }
        }
        s.traffic.sent += sent;
        s.traffic.not_sent += not_sent;
        s.traffic.sent_bytes += bytes * sent;
        if ordered {
            s.traffic.sent_ordered += sent;
        }
        if options & SEND_DONT_COPY != 0 {
            // Copied above, so the game can have its buffers back at once.
            s.buffers_returned(network, ep, &bufs, message_id);
        }
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `*const c_char`.
    pub(super) unsafe extern "system" fn party_endpoint_get_entity_id(ep: usize, out: *mut *const c_char) -> u32 {
        let s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        let Some(e) = s.endpoints.get(&ep) else {
            return E_BAD_HANDLE;
        };
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { put(out, e.entity.as_ptr()) };
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `*const c_char`.
    pub(super) unsafe extern "system" fn party_endpoint_get_entity_type(ep: usize, out: *mut *const c_char) -> u32 {
        let s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        let Some(e) = s.endpoints.get(&ep) else {
            return E_BAD_HANDLE;
        };
        let ty = s
            .users
            .get(&e.user)
            .map_or(c"title_player_account".as_ptr(), |u| u.entity_type.as_ptr());
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { put(out, ty) };
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `u8`.
    pub(super) unsafe extern "system" fn party_endpoint_is_local(ep: usize, out: *mut u8) -> u32 {
        let s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        let Some(e) = s.endpoints.get(&ep) else {
            return E_BAD_HANDLE;
        };
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { put(out, u8::from(e.peer.is_none())) };
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `u16`.
    pub(super) unsafe extern "system" fn party_endpoint_get_uid(ep: usize, out: *mut u16) -> u32 {
        let s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        let Some(e) = s.endpoints.get(&ep) else {
            return E_BAD_HANDLE;
        };
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { put(out, e.uid) };
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `usize`.
    pub(super) unsafe extern "system" fn party_endpoint_get_device(ep: usize, out: *mut usize) -> u32 {
        let s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        let Some(e) = s.endpoints.get(&ep) else {
            return E_BAD_HANDLE;
        };
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { put(out, e.device) };
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `usize`.
    pub(super) unsafe extern "system" fn party_endpoint_get_local_user(ep: usize, out: *mut usize) -> u32 {
        let s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        let Some(e) = s.endpoints.get(&ep) else {
            return E_BAD_HANDLE;
        };
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { put(out, e.user) };
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `usize`.
    pub(super) unsafe extern "system" fn party_endpoint_get_network(ep: usize, out: *mut usize) -> u32 {
        let s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        let Some(e) = s.endpoints.get(&ep) else {
            return E_BAD_HANDLE;
        };
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { put(out, e.network) };
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `count > 0`, `values` must be non-null and valid for writing `count` `u64` entries.
    pub(super) unsafe extern "system" fn party_endpoint_statistics(
        _0: usize,
        _target_count: u32,
        _targets: usize,
        count: u32,
        _types: usize,
        values: *mut u64,
    ) -> u32 {
        // SAFETY: Caller guarantees `values` holds at least `count` writable entries.
        unsafe { zero_statistics(count, values) }
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `u8`.
    pub(super) unsafe extern "system" fn party_device_is_local(device: usize, out: *mut u8) -> u32 {
        let s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        let Some(d) = s.devices.get(&device) else {
            return E_BAD_HANDLE;
        };
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { put(out, u8::from(d.peer.is_none())) };
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `*const c_char`.
    pub(super) unsafe extern "system" fn party_invitation_get_creator(inv: usize, out: *mut *const c_char) -> u32 {
        let s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        let Some(i) = s.invitations.get(&inv) else {
            return E_BAD_HANDLE;
        };
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { put(out, i.creator.as_ptr()) };
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `usize`.
    pub(super) unsafe extern "system" fn party_invitation_get_configuration(inv: usize, out: *mut usize) -> u32 {
        let s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        let Some(i) = s.invitations.get(&inv) else {
            return E_BAD_HANDLE;
        };
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { put(out, &*i.config as *const InvitationConfig as usize) };
        OK
    }
}
