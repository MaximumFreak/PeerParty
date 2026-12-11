#[allow(unused_imports)]
use super::*;
#[allow(unused_imports)]
use super::endpoints::*;
use super::state::{connect_failed, connected, pump};

// ---- the exports ----

pub(super) fn resolve(name: &str) -> Option<usize> {
    if !name.starts_with("Party") {
        return None;
    }
    if let Some(f) = chat::resolve(name) {
        return Some(f);
    }
    let f: usize = match name {
        "PartyInitialize" => party_initialize as *const () as usize,
        "PartyCleanup" => party_cleanup as *const () as usize,
        "PartyGetErrorMessage" => party_get_error_message as *const () as usize,
        "PartyStartProcessingStateChanges" => party_start_processing as *const () as usize,
        "PartyFinishProcessingStateChanges" => party_finish_processing as *const () as usize,
        "PartyGetRegions" => party_get_regions as *const () as usize,
        "PartyGetLocalDevice" => party_get_local_device as *const () as usize,
        "PartyCreateLocalUser" => party_create_local_user as *const () as usize,
        "PartyDestroyLocalUser" => party_destroy_local_user as *const () as usize,
        "PartyGetLocalUsers" => party_get_local_users as *const () as usize,
        "PartyLocalUserGetEntityId" => party_local_user_get_entity_id as *const () as usize,
        "PartyLocalUserUpdateEntityToken" => ok2 as *const () as usize,
        "PartyCreateNewNetwork" => party_create_new_network as *const () as usize,
        "PartyConnectToNetwork" => party_connect_to_network as *const () as usize,
        "PartyGetNetworks" => party_get_networks as *const () as usize,
        "PartySerializeNetworkDescriptor" => party_serialize_descriptor as *const () as usize,
        "PartyDeserializeNetworkDescriptor" => party_deserialize_descriptor as *const () as usize,
        "PartyNetworkAuthenticateLocalUser" => party_network_authenticate as *const () as usize,
        "PartyNetworkRemoveLocalUser" => party_network_remove_local_user as *const () as usize,
        "PartyNetworkCreateEndpoint" => party_network_create_endpoint as *const () as usize,
        "PartyNetworkDestroyEndpoint" => party_network_destroy_endpoint as *const () as usize,
        "PartyNetworkLeaveNetwork" => party_network_leave as *const () as usize,
        "PartyNetworkGetEndpoints" => party_network_get_endpoints as *const () as usize,
        "PartyNetworkFindEndpointByUniqueIdentifier" => party_network_find_endpoint as *const () as usize,
        "PartyNetworkGetNetworkDescriptor" => party_network_get_descriptor as *const () as usize,
        "PartyNetworkGetNetworkConfiguration" => party_network_get_configuration as *const () as usize,
        "PartyNetworkGetLocalUsers" => party_network_get_local_users as *const () as usize,
        "PartyNetworkGetDevices" => party_network_get_devices as *const () as usize,
        "PartyNetworkGetInvitations" => party_network_get_invitations as *const () as usize,
        "PartyNetworkCreateInvitation" => party_network_create_invitation as *const () as usize,
        "PartyNetworkRevokeInvitation" => party_network_revoke_invitation as *const () as usize,
        "PartyNetworkGetDeviceConnectionType" => party_network_connection_type as *const () as usize,
        "PartyNetworkGetNetworkStatistics" => party_network_statistics as *const () as usize,
        "PartyEndpointSendMessage" => party_endpoint_send as *const () as usize,
        "PartyEndpointGetEntityId" => party_endpoint_get_entity_id as *const () as usize,
        "PartyEndpointIsLocal" => party_endpoint_is_local as *const () as usize,
        "PartyEndpointGetUniqueIdentifier" => party_endpoint_get_uid as *const () as usize,
        "PartyEndpointGetDevice" => party_endpoint_get_device as *const () as usize,
        "PartyEndpointGetLocalUser" => party_endpoint_get_local_user as *const () as usize,
        "PartyEndpointGetNetwork" => party_endpoint_get_network as *const () as usize,
        "PartyEndpointGetEndpointStatistics" => party_endpoint_statistics as *const () as usize,
        "PartyEndpointFlushMessages" => ok3 as *const () as usize,
        "PartyDeviceIsLocal" => party_device_is_local as *const () as usize,
        "PartyInvitationGetCreatorEntityId" => party_invitation_get_creator as *const () as usize,
        "PartyInvitationGetInvitationConfiguration" => party_invitation_get_configuration as *const () as usize,
        "PartyDeviceGetSharedPropertyKeys" => shared::device_keys as *const () as usize,
        "PartyEndpointGetSharedPropertyKeys" => shared::endpoint_keys as *const () as usize,
        "PartyNetworkGetSharedPropertyKeys" => shared::network_keys as *const () as usize,
        "PartyChatControlGetSharedPropertyKeys" => shared::chat_keys as *const () as usize,
        "PartyDeviceGetSharedProperty" => shared::device_get as *const () as usize,
        "PartyEndpointGetSharedProperty" => shared::endpoint_get as *const () as usize,
        "PartyNetworkGetSharedProperty" => shared::network_get as *const () as usize,
        "PartyChatControlGetSharedProperty" => shared::chat_get as *const () as usize,
        "PartyDeviceSetSharedProperties" => shared::device_set as *const () as usize,
        "PartyEndpointSetSharedProperties" => shared::endpoint_set as *const () as usize,
        "PartyNetworkSetSharedProperties" => shared::network_set as *const () as usize,
        "PartyChatControlSetSharedProperties" => shared::chat_set as *const () as usize,
        "PartyDoWork" | "PartySetOption" | "PartySetWorkMode" | "PartySetThreadAffinityMask"
        | "PartySetMemoryCallbacks" | "PartySetProfilingCallbacksForMethodEntryExit" => {
            ok3 as *const () as usize
        }
        "PartyGetWorkMode" => party_get_work_mode as *const () as usize,
        "PartyGetThreadAffinityMask" => party_get_affinity as *const () as usize,
        "PartyGetMemoryCallbacks" | "PartyGetProfilingCallbacksForMethodEntryExit" => {
            two_nulls as *const () as usize
        }
        n if n.ends_with("GetCustomContext") => get_custom_context as *const () as usize,
        n if n.ends_with("SetCustomContext") => set_custom_context as *const () as usize,
        _ => {
            note(name);
            unsupported as *const () as usize
        }
    };
    Some(f)
}

pub(super) static NOTED: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);

pub(super) fn note(name: &str) {
    if crate::sys::lock(&NOTED).insert(name.to_string()) {
        crate::log::gap("party", &format!("{name} (not carried on the LAN, reports unsupported)"));
    }
}

// Generic answers. Party's C API returns its error code and writes outputs through
// pointers; on x64 extra arguments are harmless, so one body serves any arity.
crate::sys::ffi::ffi_fn! {
    pub(super) extern "system" fn unsupported() -> u32 {
        E_UNSUPPORTED
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) extern "system" fn ok2(_0: usize, _1: usize) -> u32 {
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) extern "system" fn ok3(_0: usize, _1: usize, _2: usize) -> u32 {
        OK
    }
}

/// Shared properties aren't carried on the LAN yet: each call is logged (its first ones)
/// with the keys, so a game that relies on them shows it.
mod shared {
    use super::*;

    macro_rules! carried_not {
        ($keys:ident, $get:ident, $set:ident, $what:literal) => {
            pub(super) unsafe extern "system" fn $keys(h: usize, count: *mut u32, items: *mut usize) -> u32 {
                trace(concat!("Party", $what, "GetSharedPropertyKeys"), || format!("{h:#x}: none"));
                unsafe { no_items(h, count, items) }
            }
            pub(super) unsafe extern "system" fn $get(h: usize, key: *const c_char, value: *mut DataBuffer) -> u32 {
                trace(concat!("Party", $what, "GetSharedProperty"), || format!("{h:#x} key={:?}: none", unsafe { text(key) }));
                unsafe { no_property(h, key, value) }
            }
            pub(super) unsafe extern "system" fn $set(h: usize, n: u32, keys: *const *const c_char, values: *const DataBuffer) -> u32 {
                trace(concat!("Party", $what, "SetSharedProperties"), || {
                    let set: Vec<String> = (0..n.min(16) as usize)
                        .map(|i| unsafe {
                            let k = if keys.is_null() { String::new() } else { text(*keys.add(i)) };
                            let len = if values.is_null() { 0 } else { (*values.add(i)).len };
                            format!("{k:?}={len}B")
                        })
                        .collect();
                    format!("{h:#x} n={n} {} (not carried on the LAN)", set.join(" "))
                });
                OK
            }
        };
    }

    carried_not!(device_keys, device_get, device_set, "Device");
    carried_not!(endpoint_keys, endpoint_get, endpoint_set, "Endpoint");
    carried_not!(network_keys, network_get, network_set, "Network");
    carried_not!(chat_keys, chat_get, chat_set, "ChatControl");
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn no_items(_0: usize, count: *mut u32, items: *mut usize) -> u32 {
        unsafe {
            put(count, 0);
            put(items, 0);
        }
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    /// No such property: an empty PARTY_DATA_BUFFER (all of it, pointer and size).
    pub(super) unsafe extern "system" fn no_property(_0: usize, _1: *const c_char, value: *mut DataBuffer) -> u32 {
        unsafe { put(value, DataBuffer { buffer: 0, len: 0 }) };
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn two_nulls(a: *mut usize, b: *mut usize) -> u32 {
        unsafe {
            put(a, 0);
            put(b, 0);
        }
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn party_get_work_mode(_0: usize, _1: u32, mode: *mut u32) -> u32 {
        unsafe { put(mode, 0) };
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn party_get_affinity(_0: u32, mask: *mut u64) -> u32 {
        unsafe { put(mask, u64::MAX) };
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_custom_context(obj: usize, out: *mut usize) -> u32 {
        let v = crate::sys::lock(&STATE).contexts.get(&obj).copied().unwrap_or(0);
        unsafe { put(out, v) };
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) extern "system" fn set_custom_context(obj: usize, value: usize) -> u32 {
        crate::sys::lock(&STATE).contexts.insert(obj, value);
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn party_initialize(title: *const c_char, out: *mut usize) -> u32 {
        let title = unsafe { text(title) };
        let mut s = crate::sys::lock(&STATE);
        if s.initialized {
            return E_BAD_ARG;
        }
        s.initialized = true;
        s.local_device = handle();
        let local = s.local_device;
        s.devices.insert(local, Device { peer: None });
        s.regions = vec![Region {
            name: fixed(REGION),
            rtt_ms: 1,
        }];
        s.push(ResultOnly {
            ty: REGIONS_CHANGED,
            result: SUCCEEDED,
            detail: 0,
        });
        drop(s);
        unsafe { put(out, PARTY_HANDLE) };
        let lan = net::lan().is_some();
        log!("party-lan PartyInitialize title={title} lan={lan}");
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) extern "system" fn party_cleanup(_0: usize) -> u32 {
        let mut s = crate::sys::lock(&STATE);
        if let Some(lan) = net::lan() {
            s.chats_cleanup(lan);
            for n in s.networks.values() {
                let _ = lan.leave(&n.guid);
            }
            for guid in s.hosted.keys() {
                let _ = lan.leave(guid);
            }
        }
        s.log_traffic("cleanup");
        *s = State::default();
        log!("party-lan PartyCleanup");
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn party_get_error_message(err: u32, out: *mut *const c_char) -> u32 {
        let msg: &'static std::ffi::CStr = match err {
            OK => c"Success",
            E_UNSUPPORTED => {
                c"Not supported on PeerParty's LAN (kicking, transcription and text-to-speech aren't carried)"
            }
            E_BAD_HANDLE => c"Unknown handle",
            E_NO_BUFFER => c"No audio buffer is available",
            E_NETWORK_GONE => c"The network no longer exists",
            _ => c"Invalid argument",
        };
        unsafe { put(out, msg.as_ptr()) };
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn party_start_processing(
        _0: usize,
        count: *mut u32,
        changes: *mut usize,
    ) -> u32 {
        let _ = std::panic::catch_unwind(|| {
            if net::lan().is_some() && TICKS.fetch_add(1, Ordering::Relaxed) % 256 == 0 {
                crate::host::swap::patch_imports();
            }
        });
        let mut s = crate::sys::lock(&STATE);
        pump(&mut s);
        let (n, p) = s.start_batch();
        if n > 0 {
            let kinds: Vec<u32> = s
                .in_flight
                .back()
                .map(|b| {
                    b.changes
                        .iter()
                        .map(|c| unsafe { *(c.ptr as *const u32) })
                        .filter(|t| *t != ENDPOINT_MESSAGE_RECEIVED && *t != DATA_BUFFERS_RETURNED)
                        .collect()
                })
                .unwrap_or_default();
            if !kinds.is_empty() {
                trace("state changes", || format!("{kinds:?}"));
            }
        }
        unsafe {
            put(count, n);
            put(changes, p);
        }
        OK
    }
}

pub(super) static TICKS: AtomicUsize = AtomicUsize::new(0);

crate::sys::ffi::ffi_fn! {
    /// The game returns some or all of the changes it got (from one batch or several, in
    /// any order); each must come back once.
    pub(super) unsafe extern "system" fn party_finish_processing(_0: usize, count: u32, changes: *const usize) -> u32 {
        let mut s = crate::sys::lock(&STATE);
        if count == 0 {
            return OK;
        }
        // More than it holds can't be right, so the array isn't read past what it could be.
        if changes.is_null() || count as usize > s.held() {
            return E_BAD_ARG;
        }
        let returned: Vec<usize> = (0..count as usize)
            .map(|i| unsafe { changes.add(i).read_unaligned() })
            .collect();
        s.finish_batch(&returned);
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn party_get_regions(_0: usize, count: *mut u32, regions: *mut usize) -> u32 {
        let s = crate::sys::lock(&STATE);
        unsafe {
            put(count, s.regions.len() as u32);
            put(regions, if s.regions.is_empty() { 0 } else { s.regions.as_ptr() as usize });
        }
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn party_get_local_device(_0: usize, out: *mut usize) -> u32 {
        let d = crate::sys::lock(&STATE).local_device;
        unsafe { put(out, d) };
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn party_create_local_user(
        _0: usize,
        entity: *const c_char,
        _token: *const c_char,
        out: *mut usize,
    ) -> u32 {
        let entity = unsafe { text(entity) };
        let h = handle();
        crate::sys::lock(&STATE).users.insert(
            h,
            User {
                entity: cstring(&entity),
            },
        );
        unsafe { put(out, h) };
        log!("party-lan local user {entity}");
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) extern "system" fn party_destroy_local_user(_0: usize, user: usize, async_id: usize) -> u32 {
        let mut s = crate::sys::lock(&STATE);
        if !s.users.contains_key(&user) || s.forgotten(user) {
            return E_BAD_HANDLE;
        }
        s.push(DestroyLocalUserCompleted {
            ty: DESTROY_LOCAL_USER_COMPLETED,
            result: SUCCEEDED,
            detail: 0,
            user,
            async_id,
        });
        // Kept until the game has seen that change (its entity id string with it), as
        // every other destroyed handle is.
        s.forget.push(user);
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn party_get_local_users(_0: usize, count: *mut u32, out: *mut usize) -> u32 {
        let mut s = crate::sys::lock(&STATE);
        let users: Vec<usize> = s.users.keys().copied().filter(|u| !s.forgotten(*u)).collect();
        let (n, p) = s.list("users", users);
        unsafe {
            put(count, n);
            put(out, p);
        }
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn party_local_user_get_entity_id(user: usize, out: *mut *const c_char) -> u32 {
        let s = crate::sys::lock(&STATE);
        let Some(u) = s.users.get(&user) else {
            return E_BAD_HANDLE;
        };
        unsafe { put(out, u.entity.as_ptr()) };
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe extern "system" fn party_create_new_network(
        _0: usize,
        user: usize,
        config: *const NetConfig,
        _region_count: u32,
        _regions: usize,
        invitation: *const InvitationConfig,
        async_id: usize,
        descriptor_out: *mut Descriptor,
        applied_invitation: *mut c_char,
    ) -> u32 {
        let Some(lan) = net::lan() else {
            return E_UNSUPPORTED;
        };
        let config = if config.is_null() {
            NetConfig {
                max_users: 8,
                max_devices: 8,
                max_users_per_device: 1,
                max_devices_per_user: 1,
                max_endpoints_per_device: 1,
                direct_peer: 0,
            }
        } else {
            unsafe { config.read_unaligned() }
        };
        let invitation_id = if invitation.is_null() {
            String::new()
        } else {
            unsafe { text((*invitation).identifier as *const c_char) }
        };
        let invitation_id = if invitation_id.is_empty() {
            new_guid()
        } else {
            invitation_id
        };
        let entities = unsafe { invitation_entities(invitation) };
        let revocability = if invitation.is_null() { 0 } else { unsafe { (*invitation).revocability } };
        let guid = new_guid();
        let mut lobby = Lobby::new(NS);
        lobby.id = guid.clone();
        lobby.max_members = config.max_devices.clamp(1, 32);
        // A network is joined by its id, which the game hands out through its own lobby
        // or invite. Left public, a stranger could list every network and walk into any:
        // this way a public player gets in from a lobby they share with us, or invited.
        lobby.permission = peerparty_core::Permission::Friends;
        lobby.join_by_id = true;
        lobby.host_migration = true;
        // The network's first invitation is our user's, as Party has it (auth.rs).
        lobby.members = vec![Member { id: lan.me(), attrs: vec![auth::invitation_attr(&invitation_id, &entities, revocability)] }];
        if let Err(e) = lan.create_lobby(lobby) {
            log!("party-lan could not create a network: {e:?}");
            return E_UNSUPPORTED;
        }
        let descriptor = descriptor_for(&guid);
        unsafe { put(descriptor_out, descriptor) };
        if !applied_invitation.is_null() {
            let bytes: [u8; INVITATION_ID_BUFFER] = fixed(&invitation_id);
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), applied_invitation.cast(), bytes.len())
            };
        }
        log!(
            "party-lan created network {guid} for {} devices (invitation {invitation_id})",
            config.max_devices
        );
        let mut s = crate::sys::lock(&STATE);
        s.hosted.insert(guid, (config, invitation_id.clone(), entities, revocability));
        s.push_with(
            CreateNewNetworkCompleted {
                ty: CREATE_NEW_NETWORK_COMPLETED,
                result: SUCCEEDED,
                detail: 0,
                user,
                config,
                region_count: 0,
                regions: 0,
                async_id,
                descriptor,
                applied_invitation: 0,
            },
            Vec::new(),
            Vec::new(),
            Some(cstring(&invitation_id)),
            |c, _, _, t| c.applied_invitation = t,
        );
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn party_connect_to_network(
        _0: usize,
        descriptor: *const Descriptor,
        async_id: usize,
        out: *mut usize,
    ) -> u32 {
        let Some(lan) = net::lan() else {
            return E_UNSUPPORTED;
        };
        if descriptor.is_null() {
            return E_BAD_ARG;
        }
        let descriptor = unsafe { descriptor.read_unaligned() };
        let guid = fixed_str(&descriptor.id);
        let mut s = crate::sys::lock(&STATE);
        if let Some(h) = s.network_of_guid(&guid) {
            unsafe { put(out, h) };
            return OK;
        }
        let (config, invitation, entities, revocability) = s.hosted.remove(&guid).unwrap_or((
            NetConfig {
                max_users: 32,
                max_devices: 32,
                max_users_per_device: 1,
                max_devices_per_user: 1,
                max_endpoints_per_device: 1,
                direct_peer: 0,
            },
            String::new(),
            Vec::new(),
            0,
        ));
        let h = handle();
        s.networks.insert(
            h,
            Network {
                guid: guid.clone(),
                descriptor,
                config: Box::new(config),
                connected: false,
                user: 0,
                local_endpoint: None,
                remote: Vec::new(),
                invitations: Vec::new(),
                devices: Vec::new(),
                chats: Vec::new(),
                local_chats: Vec::new(),
                pending_chats: Vec::new(),
                auth: None,
                held_endpoint: None,
                connect_async: async_id,
            },
        );
        unsafe { put(out, h) };
        let me = crate::playfab::entity_id();
        if !invitation.is_empty() {
            s.add_invitation(h, &invitation, &me, &entities, revocability);
        }
        if lan.is_owner(&guid) || lan.lobby(&guid).is_some() {
            if let Some(n) = s.networks.get_mut(&h) {
                n.connected = true;
            }
            log!("party-lan connected to our network {guid}");
            connected(&mut s, h, descriptor, async_id);
        } else {
            log!("party-lan joining network {guid}");
            if let Err(e) = lan.join_by_id(NS, &guid) {
                // No JoinDone comes: it fails now, as one that came back would.
                log!("party-lan join {guid}: {e:?}");
                connect_failed(&mut s, lan, h, NETWORK_NO_LONGER_EXISTS);
            }
        }
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn party_get_networks(_0: usize, count: *mut u32, out: *mut usize) -> u32 {
        let mut s = crate::sys::lock(&STATE);
        let nets: Vec<usize> = s.networks.keys().copied().filter(|n| !s.forgotten(*n)).collect();
        let (n, p) = s.list("networks", nets);
        unsafe {
            put(count, n);
            put(out, p);
        }
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn party_serialize_descriptor(descriptor: *const Descriptor, out: *mut c_char) -> u32 {
        if descriptor.is_null() || out.is_null() {
            return E_BAD_ARG;
        }
        let guid = fixed_str(unsafe { &(*descriptor).id });
        let text = format!("{DESCRIPTOR_PREFIX}{guid}");
        let bytes: [u8; 449] = fixed(&text);
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), out.cast(), (text.len() + 1).min(bytes.len())) };
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn party_deserialize_descriptor(text_in: *const c_char, out: *mut Descriptor) -> u32 {
        let text = unsafe { text(text_in) };
        let Some(guid) = text.strip_prefix(DESCRIPTOR_PREFIX) else {
            log!("party-lan descriptor not from peerparty: {text}");
            return E_BAD_ARG;
        };
        unsafe { put(out, descriptor_for(guid)) };
        OK
    }
}

