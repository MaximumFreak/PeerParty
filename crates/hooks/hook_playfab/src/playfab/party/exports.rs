use peerparty_core::sync::traced::Mutex;

use super::endpoints::*;
use super::state::{connect_failed, connected, pump};
use super::*;
use crate::playfab::common::{pf_exports, pf_getter, pf_stubs};

// ---- the exports ----

pf_exports! {
    prefix: "Party";
    delegate: chat::resolve;
    "PartyInitialize" => party_initialize,
    "PartyCleanup" => party_cleanup,
    "PartyGetErrorMessage" => party_get_error_message,
    "PartyStartProcessingStateChanges" => party_start_processing,
    "PartyFinishProcessingStateChanges" => party_finish_processing,
    "PartyGetRegions" => party_get_regions,
    "PartyGetLocalDevice" => party_get_local_device,
    "PartyCreateLocalUser" => party_create_local_user,
    "PartyCreateLocalUserWithEntityType" => party_create_local_user_with_entity_type,
    "PartyDestroyLocalUser" => party_destroy_local_user,
    "PartyGetLocalUsers" => party_get_local_users,
    "PartyLocalUserGetEntityId" => party_local_user_get_entity_id,
    "PartyLocalUserGetEntityType" => party_local_user_get_entity_type,
    "PartyLocalUserUpdateEntityToken" => ok2,
    "PartyCreateNewNetwork" => party_create_new_network,
    "PartyConnectToNetwork" => party_connect_to_network,
    "PartyGetNetworks" => party_get_networks,
    "PartySerializeNetworkDescriptor" => party_serialize_descriptor,
    "PartyDeserializeNetworkDescriptor" => party_deserialize_descriptor,
    "PartyNetworkAuthenticateLocalUser" => party_network_authenticate,
    "PartyNetworkRemoveLocalUser" => party_network_remove_local_user,
    "PartyNetworkCreateEndpoint" => party_network_create_endpoint,
    "PartyNetworkDestroyEndpoint" => party_network_destroy_endpoint,
    "PartyNetworkLeaveNetwork" => party_network_leave,
    "PartyNetworkGetEndpoints" => party_network_get_endpoints,
    "PartyNetworkFindEndpointByUniqueIdentifier" => party_network_find_endpoint,
    "PartyNetworkGetNetworkDescriptor" => party_network_get_descriptor,
    "PartyNetworkGetNetworkConfiguration" => party_network_get_configuration,
    "PartyNetworkGetLocalUsers" => party_network_get_local_users,
    "PartyNetworkGetDevices" => party_network_get_devices,
    "PartyNetworkGetInvitations" => party_network_get_invitations,
    "PartyNetworkCreateInvitation" => party_network_create_invitation,
    "PartyNetworkRevokeInvitation" => party_network_revoke_invitation,
    "PartyNetworkGetDeviceConnectionType" => party_network_connection_type,
    "PartyNetworkGetNetworkStatistics" => party_network_statistics,
    "PartyEndpointSendMessage" => party_endpoint_send,
    "PartyEndpointGetEntityId" => party_endpoint_get_entity_id,
    "PartyEndpointGetEntityType" => party_endpoint_get_entity_type,
    "PartyEndpointIsLocal" => party_endpoint_is_local,
    "PartyEndpointGetUniqueIdentifier" => party_endpoint_get_uid,
    "PartyEndpointGetDevice" => party_endpoint_get_device,
    "PartyEndpointGetLocalUser" => party_endpoint_get_local_user,
    "PartyEndpointGetNetwork" => party_endpoint_get_network,
    "PartyEndpointGetEndpointStatistics" => party_endpoint_statistics,
    "PartyEndpointFlushMessages" => ok3,
    "PartyDeviceIsLocal" => party_device_is_local,
    "PartyInvitationGetCreatorEntityId" => party_invitation_get_creator,
    "PartyInvitationGetInvitationConfiguration" => party_invitation_get_configuration,
    "PartyDeviceGetSharedPropertyKeys" => shared::device_keys,
    "PartyEndpointGetSharedPropertyKeys" => shared::endpoint_keys,
    "PartyNetworkGetSharedPropertyKeys" => shared::network_keys,
    "PartyChatControlGetSharedPropertyKeys" => shared::chat_keys,
    "PartyDeviceGetSharedProperty" => shared::device_get,
    "PartyEndpointGetSharedProperty" => shared::endpoint_get,
    "PartyNetworkGetSharedProperty" => shared::network_get,
    "PartyChatControlGetSharedProperty" => shared::chat_get,
    "PartyDeviceSetSharedProperties" => shared::device_set,
    "PartyEndpointSetSharedProperties" => shared::endpoint_set,
    "PartyNetworkSetSharedProperties" => shared::network_set,
    "PartyChatControlSetSharedProperties" => shared::chat_set,
    "PartyDoWork" | "PartySetOption" | "PartySetWorkMode" | "PartySetThreadAffinityMask"
    | "PartySetMemoryCallbacks" | "PartySetProfilingCallbacksForMethodEntryExit" => ok3,
    "PartyGetWorkMode" => party_get_work_mode,
    "PartyGetThreadAffinityMask" => party_get_affinity,
    "PartyGetMemoryCallbacks" | "PartyGetProfilingCallbacksForMethodEntryExit" => two_nulls;
    fallback |name| => {
        note(name);
        unsupported as *const () as usize
    }
}

pub(super) static NOTED: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new("playfab.party.noted", HashSet::new()));

pub(super) fn note(name: &str) {
    let mut noted = crate::sys::lock(&NOTED);
    if !noted.contains(name) {
        noted.insert(name.to_string());
        drop(noted);
        crate::log::gap(
            "party",
            &format!("{name} (not carried on the LAN, reports unsupported)"),
        );
    }
}

// Generic answers. Party's C API returns its error code and writes outputs through
// pointers; on x64 extra arguments are harmless, so one body serves any arity.
pf_stubs!(ret: u32, ok: OK, unsupported: E_UNSUPPORTED, state: STATE);

pf_getter! {
    safe;
    pub(super) ok3(_0: usize, _1: usize, _2: usize) -> u32 => OK;
}

/// Shared properties aren't carried on the LAN yet: each call is logged (its first ones)
/// with the keys, so a game that relies on them shows it.
mod shared {
    use super::*;

    macro_rules! carried_not {
        ($keys:ident, $get:ident, $set:ident, $what:literal) => {
            crate::sys::ffi::ffi_fn! {
                /// # Safety
                /// If `count` or `items` is non-null, it must be valid for writing.
                pub(super) unsafe extern "system" fn $keys(
                    h: usize,
                    count: *mut u32,
                    items: *mut usize,
                ) -> u32 {
                    trace(concat!("Party", $what, "GetSharedPropertyKeys"), || {
                        format!("{h:#x}: none")
                    });
                    // SAFETY: Caller guarantees `count` and `items` are valid for writes if non-null.
                    unsafe { no_items(h, count, items) }
                }
            }
            crate::sys::ffi::ffi_fn! {
                /// # Safety
                /// If `key` is non-null it must point to a NUL-terminated C string; if
                /// `value` is non-null it must be valid for writing a `DataBuffer`.
                pub(super) unsafe extern "system" fn $get(
                    h: usize,
                    key: *const c_char,
                    value: *mut DataBuffer,
                ) -> u32 {
                    trace(concat!("Party", $what, "GetSharedProperty"), || {
                        // SAFETY: Caller guarantees `key` is a readable C string if non-null.
                        format!("{h:#x} key={:?}: none", unsafe { text(key) })
                    });
                    // SAFETY: Caller guarantees `key` and `value` satisfy `no_property`'s contract.
                    unsafe { no_property(h, key, value) }
                }
            }
            crate::sys::ffi::ffi_fn! {
                /// # Safety
                /// If `keys` is non-null it must point to at least `n` (clamped to 16)
                /// string pointers; if `values` is non-null it must point to at least `n`
                /// (clamped to 16) readable `DataBuffer` entries.
                pub(super) unsafe extern "system" fn $set(
                    h: usize,
                    n: u32,
                    keys: *const *const c_char,
                    values: *const DataBuffer,
                ) -> u32 {
                    trace(concat!("Party", $what, "SetSharedProperties"), || {
                        let set: Vec<String> = (0..n.min(16) as usize)
                            .map(|i| {
                                let k = if keys.is_null() {
                                    String::new()
                                } else {
                                    // SAFETY: Caller guarantees `keys` holds at least `n.min(16)` readable pointers.
                                    unsafe { text(keys.add(i).read_unaligned()) }
                                };
                                let len = if values.is_null() {
                                    0
                                } else {
                                    // SAFETY: Caller guarantees `values` holds at least `n.min(16)` readable `DataBuffer`s.
                                    unsafe { values.add(i).read_unaligned().len }
                                };
                                format!("{k:?}={len}B")
                            })
                            .collect();
                        format!("{h:#x} n={n} {} (not carried on the LAN)", set.join(" "))
                    });
                    OK
                }
            }
        };
    }

    carried_not!(device_keys, device_get, device_set, "Device");
    carried_not!(endpoint_keys, endpoint_get, endpoint_set, "Endpoint");
    carried_not!(network_keys, network_get, network_set, "Network");
    carried_not!(chat_keys, chat_get, chat_set, "ChatControl");
}

pf_getter! {
    /// No such property: an empty PARTY_DATA_BUFFER (all of it, pointer and size).
    ///
    /// # Safety
    /// If `value` is non-null, it must be valid for writing a `DataBuffer`.
    pub(super) no_property(_0: usize, _1: *const c_char, value: *mut DataBuffer) -> u32 => {
        // SAFETY: Caller guarantees `value` is valid for writes if non-null.
        unsafe { put(value, DataBuffer { buffer: 0, len: 0 }) };
        OK
    };
    /// # Safety
    /// If `a` or `b` is non-null, it must be valid for writing a `usize`.
    pub(super) two_nulls(a: *mut usize, b: *mut usize) -> u32 => {
        // SAFETY: Caller guarantees `a` and `b` are valid for writes if non-null.
        unsafe { put(a, 0); put(b, 0); }
        OK
    };
    /// # Safety
    /// If `mode` is non-null, it must be valid for writing a `u32`.
    pub(super) party_get_work_mode(_0: usize, _1: u32, mode: *mut u32) -> u32 => {
        // SAFETY: Caller guarantees `mode` is valid for writes if non-null.
        unsafe { put(mode, 0) };
        OK
    };
    /// # Safety
    /// If `mask` is non-null, it must be valid for writing a `u64`.
    pub(super) party_get_affinity(_0: u32, mask: *mut u64) -> u32 => {
        // SAFETY: Caller guarantees `mask` is valid for writes if non-null.
        unsafe { put(mask, u64::MAX) };
        OK
    };
    /// # Safety
    /// If `count` or `regions` is non-null, it must be valid for writing.
    pub(super) party_get_regions(_0: usize, count: *mut u32, regions: *mut usize) -> u32 => {
        let s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        // SAFETY: Caller guarantees `count` and `regions` are valid for writes if non-null.
        unsafe {
            put(count, s.regions.len() as u32);
            put(regions, if s.regions.is_empty() { 0 } else { s.regions.as_ptr() as usize });
        }
        OK
    };
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `usize`.
    pub(super) party_get_local_device(_0: usize, out: *mut usize) -> u32 => {
        let d = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state").local_device;
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { put(out, d) };
        OK
    };
    /// # Safety
    /// If `count` or `out` is non-null, it must be valid for writing.
    pub(super) party_get_local_users(_0: usize, count: *mut u32, out: *mut usize) -> u32 => {
        let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        let users: Vec<usize> = s.users.keys().copied().filter(|u| !s.forgotten(*u)).collect();
        let (n, p) = s.list(users);
        // SAFETY: Caller guarantees `count` and `out` are valid for writes if non-null.
        unsafe { put(count, n); put(out, p); }
        OK
    };
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `*const c_char`.
    pub(super) party_local_user_get_entity_id(user: usize, out: *mut *const c_char) -> u32 => {
        let s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        let Some(u) = s.users.get(&user) else { return E_BAD_HANDLE; };
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { put(out, u.entity.as_ptr()) };
        OK
    };
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `*const c_char`.
    pub(super) party_local_user_get_entity_type(user: usize, out: *mut *const c_char) -> u32 => {
        let s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        let Some(u) = s.users.get(&user) else { return E_BAD_HANDLE; };
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { put(out, u.entity_type.as_ptr()) };
        OK
    };
    /// # Safety
    /// If `count` or `out` is non-null, it must be valid for writing.
    pub(super) party_get_networks(_0: usize, count: *mut u32, out: *mut usize) -> u32 => {
        let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        let nets: Vec<usize> = s.networks.keys().copied().filter(|n| !s.forgotten(*n)).collect();
        let (n, p) = s.list(nets);
        // SAFETY: Caller guarantees `count` and `out` are valid for writes if non-null.
        unsafe { put(count, n); put(out, p); }
        OK
    };
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `out` is non-null it must be valid for writing a `usize`; in unified mode
    /// `first` must point to a valid `PartyInitConfig`, otherwise to a C string title ID.
    pub(super) unsafe extern "system" fn party_initialize(first: usize, out: *mut usize) -> u32 {
        let unified = UNIFIED.load(Ordering::Relaxed);
        if unified && first == 0 {
            return E_BAD_ARG;
        }
        let title = crate::playfab::common::read_init_title(first, unified);
        let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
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
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { put(out, PARTY_HANDLE) };
        let lan = net::lan().is_some();
        log!("party-lan PartyInitialize title={title} unified={unified} lan={lan}");
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) extern "system" fn party_cleanup(_0: usize) -> u32 {
        let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        if let Some(lan) = net::lan() {
            s.chats_cleanup(lan);
            for n in s.networks.values() {
                let _ = lan.leave(&n.guid);
                lan.close_socket(&n.socket);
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
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `*const c_char`.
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
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { put(out, msg.as_ptr()) };
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `count` or `changes` is non-null, it must be valid for writing.
    pub(super) unsafe extern "system" fn party_start_processing(
        _0: usize,
        count: *mut u32,
        changes: *mut usize,
    ) -> u32 {
        let _ = std::panic::catch_unwind(|| {
            if net::lan().is_some() && TICKS.fetch_add(1, Ordering::Relaxed).is_multiple_of(256) {
                crate::swap::patch_imports();
            }
        });
        let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        pump(&mut s);
        let (n, p) = s.start_batch();
        if n > 0 && s.in_flight.back().is_some_and(|b| b.has_non_message) {
            trace("state changes", || {
                let kinds: Vec<u32> = s
                    .in_flight
                    .back()
                    .map(|b| {
                        b.changes
                            .iter()
                            // SAFETY: Every queued change starts with a `u32` type tag inside `_data`.
                            .map(|c| unsafe { *(c.ptr as *const u32) })
                            .filter(|t| {
                                *t != ENDPOINT_MESSAGE_RECEIVED && *t != DATA_BUFFERS_RETURNED
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                format!("{kinds:?}")
            });
        }
        // SAFETY: Caller guarantees `count` and `changes` are valid for writes if non-null.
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
    ///
    /// # Safety
    /// If `count > 0`, `changes` must be non-null and readable for `count` `usize` entries.
    pub(super) unsafe extern "system" fn party_finish_processing(_0: usize, count: u32, changes: *const usize) -> u32 {
        let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        if count == 0 {
            return OK;
        }
        // More than it holds can't be right, so the array isn't read past what it could be.
        if changes.is_null() || count as usize > s.held() {
            return E_BAD_ARG;
        }
        const STACK_CAP: usize = 32;
        let n = count as usize;
        if n <= STACK_CAP {
            let mut stack = [0usize; STACK_CAP];
            for (i, slot) in stack.iter_mut().take(n).enumerate() {
                // SAFETY: Caller guarantees `changes` holds at least `n` readable entries.
                *slot = unsafe { changes.add(i).read_unaligned() };
            }
            s.finish_batch(stack.get(..n).unwrap_or(&[]));
        } else {
            let returned: Vec<usize> = (0..n)
                // SAFETY: Caller guarantees `changes` holds at least `n` readable entries.
                .map(|i| unsafe { changes.add(i).read_unaligned() })
                .collect();
            s.finish_batch(&returned);
        }
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    /// Standalone SDK v1: `(handle, entity_id: *const c_char, token: *const c_char, out: *mut usize)`.
    /// Unified SDK v2: `(handle, entity_handle: PFEntityHandle, out: *mut usize)`.
    ///
    /// # Safety
    /// In v1 mode, `arg1` must be a readable C string (or null) and `arg3` a writable
    /// `*mut usize`; in v2 mode, `arg1` must be a valid `PFEntityHandle` and `arg2` a
    /// writable `*mut usize`.
    pub(super) unsafe extern "system" fn party_create_local_user(
        _0: usize,
        arg1: usize,
        arg2: usize,
        arg3: *mut usize,
    ) -> u32 {
        let (entity, entity_type, out) = if UNIFIED.load(Ordering::Relaxed) {
            let Some((id, ty)) = crate::playfab::common::resolve_entity_handle(arg1) else {
                return E_BAD_ARG;
            };
            (id, ty, arg2 as *mut usize)
        } else {
            // SAFETY: In v1 mode, caller guarantees `arg1` is null or a readable C string.
            let entity = unsafe { text(arg1 as *const c_char) };
            (entity, "title_player_account".to_string(), arg3)
        };
        if out.is_null() {
            return E_BAD_ARG;
        }
        let h = handle();
        crate::playfab::common::lock_sdk(&STATE, "playfab.party.state").users.insert(
            h,
            User {
                entity: cstring(&entity),
                entity_type: cstring(&entity_type),
            },
        );
        // SAFETY: Checked non-null; caller guarantees `out` is valid for writes.
        unsafe { put(out, h) };
        log!("party-lan local user {entity} ({entity_type})");
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// `entity` and `entity_type` must be null or readable NUL-terminated C strings;
    /// `out` must be null or valid for writing a `usize`.
    pub(super) unsafe extern "system" fn party_create_local_user_with_entity_type(
        _0: usize,
        entity: *const c_char,
        entity_type: *const c_char,
        _token: *const c_char,
        out: *mut usize,
    ) -> u32 {
        if out.is_null() {
            return E_BAD_ARG;
        }
        // SAFETY: Caller guarantees `entity` and `entity_type` are readable C strings if non-null.
        let entity = unsafe { text(entity) };
        // SAFETY: Caller guarantees `entity_type` is a readable C string if non-null.
        let ty = unsafe { text(entity_type) };
        let ty = if ty.is_empty() {
            "title_player_account".to_string()
        } else {
            ty
        };
        let h = handle();
        crate::playfab::common::lock_sdk(&STATE, "playfab.party.state").users.insert(
            h,
            User {
                entity: cstring(&entity),
                entity_type: cstring(&ty),
            },
        );
        // SAFETY: Checked non-null; caller guarantees `out` is valid for writes.
        unsafe { put(out, h) };
        log!("party-lan local user {entity} ({ty})");
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) extern "system" fn party_destroy_local_user(_0: usize, user: usize, async_id: usize) -> u32 {
        let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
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
    /// # Safety
    /// Non-null input pointers (`config`, `invitation`) must be valid for reads (with
    /// readable C strings inside `invitation`); non-null output pointers (`descriptor_out`,
    /// `applied_invitation` of at least `INVITATION_ID_BUFFER` bytes) must be valid for writes.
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
            // SAFETY: Caller guarantees `config` is valid for reads when non-null.
            unsafe { config.read_unaligned() }
        };
        let invitation_id = if invitation.is_null() {
            String::new()
        } else {
            // SAFETY: Caller guarantees `invitation` and its `identifier` string are valid when non-null.
            unsafe { text((*invitation).identifier as *const c_char) }
        };
        let invitation_id = if invitation_id.is_empty() {
            new_guid()
        } else {
            invitation_id
        };
        // SAFETY: Caller guarantees `invitation` satisfies `invitation_entities`'s contract.
        let entities = unsafe { invitation_entities(invitation) };
        // SAFETY: Caller guarantees `invitation` is valid for reads when non-null.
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
        // SAFETY: Caller guarantees `descriptor_out` is valid for writes if non-null.
        unsafe { put(descriptor_out, descriptor) };
        if !applied_invitation.is_null() {
            let bytes: [u8; INVITATION_ID_BUFFER] = fixed(&invitation_id);
            // SAFETY: Caller guarantees `applied_invitation` has room for `INVITATION_ID_BUFFER` bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), applied_invitation.cast(), bytes.len());
            };
        }
        log!(
            "party-lan created network {guid} for {} devices (invitation {invitation_id})",
            config.max_devices
        );
        let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        const MAX_HOSTED: usize = 64;
        let st_ref = &mut *s;
        crate::util::baas::bounded_fifo_insert(
            &mut st_ref.hosted,
            &mut st_ref.hosted_order,
            guid,
            (config, invitation_id.clone(), entities, revocability),
            MAX_HOSTED,
            false,
        );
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
    /// # Safety
    /// If `descriptor` is non-null, it must be valid for reading a `Descriptor`; if
    /// `out` is non-null, it must be valid for writing a `usize`.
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
        // SAFETY: Checked non-null; caller guarantees `descriptor` is valid for reads.
        let descriptor = unsafe { descriptor.read_unaligned() };
        let guid = fixed_str(&descriptor.id);
        if guid.is_empty() {
            return E_BAD_ARG;
        }
        let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        if let Some(h) = s.network_of_guid(&guid) {
            // SAFETY: Caller guarantees `out` is valid for writes if non-null.
            unsafe { put(out, h) };
            return OK;
        }
        s.hosted_order.retain(|g| g != &guid);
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
                socket: format!("{SOCKET_PREFIX}{guid}").into_boxed_str(),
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
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { put(out, h) };
        let me = crate::playfab::common::entity_id();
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
    /// # Safety
    /// If non-null, `descriptor` must point to a valid `Descriptor` and `out` must have
    /// space for at least `text.len() + 1` bytes (up to 449 bytes).
    pub(super) unsafe extern "system" fn party_serialize_descriptor(descriptor: *const Descriptor, out: *mut c_char) -> u32 {
        if descriptor.is_null() || out.is_null() {
            return E_BAD_ARG;
        }
        // SAFETY: Checked non-null; caller guarantees `descriptor` is valid for reads.
        let guid = fixed_str(unsafe { &(*descriptor).id });
        let text = format!("{DESCRIPTOR_PREFIX}{guid}");
        let bytes: [u8; 449] = fixed(&text);
        // SAFETY: Caller guarantees `out` has capacity for the serialized descriptor bytes.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), out.cast(), (text.len() + 1).min(bytes.len())) };
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `text_in` is non-null, it must point to a readable NUL-terminated C string; if
    /// `out` is non-null, it must be valid for writing a `Descriptor`.
    pub(super) unsafe extern "system" fn party_deserialize_descriptor(text_in: *const c_char, out: *mut Descriptor) -> u32 {
        // SAFETY: Caller guarantees `text_in` is a readable C string if non-null.
        let text = unsafe { text(text_in) };
        let Some(guid) = text.strip_prefix(DESCRIPTOR_PREFIX).filter(|g| !g.is_empty()) else {
            log!("party-lan descriptor not from peerparty: {text}");
            return E_BAD_ARG;
        };
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { put(out, descriptor_for(guid)) };
        OK
    }
}
