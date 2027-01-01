use super::*;

// ============================================================================
// IDiscordNetworkManager
// ============================================================================

/// Bumped whenever network peer/channel routing or core lifetime changes so the
/// thread-local `net_send_message` route cache never serves a stale `(PeerId, reliable)`.
static NET_ROUTE_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

type NetRouteCache = (
    u64,
    usize,
    DiscordNetworkPeerId,
    DiscordNetworkChannelId,
    PeerId,
    bool,
);

thread_local! {
    static NET_ROUTE_CACHE: std::cell::Cell<Option<NetRouteCache>> = const { std::cell::Cell::new(None) };
}

pub(crate) fn bump_net_route_epoch() {
    NET_ROUTE_EPOCH.fetch_add(1, Ordering::Release);
}

pub fn network_vtable() -> IDiscordNetworkManager {
    IDiscordNetworkManager {
        get_peer_id: net_get_peer_id,
        flush: net_flush,
        open_peer: net_open_peer,
        update_peer: net_update_peer,
        close_peer: net_close_peer,
        open_channel: net_open_channel,
        close_channel: net_close_channel,
        send_message: net_send_message,
    }
}

ffi_fn! {
    unsafe extern "C" fn net_get_peer_id(
        _mgr: *mut IDiscordNetworkManager,
        peer_id: *mut DiscordNetworkPeerId,
    ) {
        if !peer_id.is_null() {
            // SAFETY: Non-null `peer_id` is the out-parameter provided by the caller.
            unsafe { *peer_id = my_user_id() as u64 };
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn net_flush(_mgr: *mut IDiscordNetworkManager) -> i32 {
        if let Some(lan) = lan() {
            lan.tick();
        }
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn net_open_peer(
        mgr: *mut IDiscordNetworkManager,
        peer_id: DiscordNetworkPeerId,
        route_data: *const c_char,
    ) -> i32 {
        // SAFETY: `mgr` is the `NetworkManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<NetworkManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let route = read_cstr(route_data);
        let mut st = lock_sdk(&core.state, "discord.net");
        let resolved = peer_from_route(&route).or_else(|| peer_of_user(&mut st, peer_id as i64));
        st.insert_net_peer(peer_id, resolved);
        bump_net_route_epoch();
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn net_update_peer(
        mgr: *mut IDiscordNetworkManager,
        peer_id: DiscordNetworkPeerId,
        route_data: *const c_char,
    ) -> i32 {
        // SAFETY: Forwards the caller-supplied arguments directly to `net_open_peer`.
        unsafe { net_open_peer(mgr, peer_id, route_data) }
    }
}

ffi_fn! {
    unsafe extern "C" fn net_close_peer(
        mgr: *mut IDiscordNetworkManager,
        peer_id: DiscordNetworkPeerId,
    ) -> i32 {
        // SAFETY: `mgr` is the `NetworkManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<NetworkManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let peer_to_close = {
            let mut st = lock_sdk(&core.state, "discord.net");
            let p = st.net_peers.remove(&peer_id).flatten();
            st.net_channels.retain(|&(pid, _), _| pid != peer_id);
            st.order.net_channels.retain(|&(pid, _)| pid != peer_id);
            bump_net_route_epoch();
            p
        };
        if let Some(peer) = peer_to_close
            && let Some(lan) = lan()
        {
            lan.close(peer, Some(SOCK_NET));
        }
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn net_open_channel(
        mgr: *mut IDiscordNetworkManager,
        peer_id: DiscordNetworkPeerId,
        channel_id: DiscordNetworkChannelId,
        reliable: bool,
    ) -> i32 {
        // SAFETY: `mgr` is the `NetworkManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<NetworkManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        lock_sdk(&core.state, "discord.net").open_net_channel(peer_id, channel_id, reliable);
        bump_net_route_epoch();
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn net_close_channel(
        mgr: *mut IDiscordNetworkManager,
        peer_id: DiscordNetworkPeerId,
        channel_id: DiscordNetworkChannelId,
    ) -> i32 {
        // SAFETY: `mgr` is the `NetworkManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<NetworkManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let mut st = lock_sdk(&core.state, "discord.net");
        st.net_channels.remove(&(peer_id, channel_id));
        st.order
            .net_channels
            .retain(|&k| k != (peer_id, channel_id));
        bump_net_route_epoch();
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn net_send_message(
        mgr: *mut IDiscordNetworkManager,
        peer_id: DiscordNetworkPeerId,
        channel_id: DiscordNetworkChannelId,
        data: *mut u8,
        data_length: u32,
    ) -> i32 {
        // SAFETY: `mgr` is the `NetworkManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<NetworkManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        // SAFETY: `bounded_payload` validates null, length, and readability before creating a slice.
        let Some(payload) = (unsafe { bounded_payload(data, data_length, MAX_NETWORK_MESSAGE_LEN) })
        else {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        };
        let core_key = core as *const CoreObject as usize;
        let epoch = NET_ROUTE_EPOCH.load(Ordering::Acquire);
        let cached = NET_ROUTE_CACHE.with(|c| {
            c.get().and_then(|(e, ck, pid, cid, peer, rel)| {
                if e == epoch && ck == core_key && pid == peer_id && cid == channel_id {
                    Some((rel, peer))
                } else {
                    None
                }
            })
        });
        let (reliable, peer) = match cached {
            Some(hit) => hit,
            None => {
                let (reliable, peer) = {
                    let mut st = lock_sdk(&core.state, "discord.net");
                    let reliable = st
                        .net_channels
                        .get(&(peer_id, channel_id))
                        .copied()
                        .unwrap_or(true);
                    let peer = st
                        .net_peers
                        .get(&peer_id)
                        .copied()
                        .flatten()
                        .or_else(|| peer_of_user(&mut st, peer_id as i64));
                    (reliable, peer)
                };
                let Some(peer) = peer else {
                    return DISCORD_RESULT_NOT_FOUND;
                };
                if NET_ROUTE_EPOCH.load(Ordering::Acquire) == epoch {
                    NET_ROUTE_CACHE.with(|c| {
                        c.set(Some((
                            epoch,
                            core_key,
                            peer_id,
                            channel_id,
                            peer,
                            reliable,
                        )));
                    });
                }
                (reliable, peer)
            }
        };
        if let Some(lan) = lan() {
            lan.send(
                peer,
                SOCK_NET,
                channel_id,
                payload,
                peerparty_core::SendOpts::reliable(reliable),
            );
        }
        DISCORD_RESULT_OK
    }
}

// ============================================================================
// IDiscordOverlayManager
// ============================================================================

pub fn overlay_vtable() -> IDiscordOverlayManager {
    IDiscordOverlayManager {
        is_enabled: overlay_is_enabled,
        is_locked: overlay_is_locked,
        set_locked: overlay_set_locked,
        open_activity_invite: overlay_open_activity_invite,
        open_guild_invite: overlay_open_guild_invite,
        open_voice_settings: overlay_open_voice_settings,
        init_drawing_dxgi: overlay_init_drawing_dxgi,
        on_present: overlay_on_present,
        forward_message: overlay_forward_message,
        key_event: overlay_key_event,
        char_event: overlay_char_event,
        mouse_button_event: overlay_mouse_button_event,
        mouse_motion_event: overlay_mouse_motion_event,
        ime_commit_text: overlay_ime_commit_text,
        ime_set_composition: overlay_ime_set_composition,
        ime_cancel_composition: overlay_ime_cancel_composition,
        set_ime_composition_range_callback: overlay_set_ime_composition_range_callback,
        set_ime_selection_bounds_callback: overlay_set_ime_selection_bounds_callback,
        is_point_inside_click_zone: overlay_is_point_inside_click_zone,
    }
}

ffi_fn! {
    unsafe extern "C" fn overlay_is_enabled(_mgr: *mut IDiscordOverlayManager, enabled: *mut bool) {
        if !enabled.is_null() {
            // SAFETY: Non-null `enabled` is the out-parameter provided by the caller.
            unsafe { *enabled = true };
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn overlay_is_locked(_mgr: *mut IDiscordOverlayManager, locked: *mut bool) {
        if !locked.is_null() {
            let visible = OVERLAY_VISIBLE.load(Ordering::Acquire) || overlay::visible();
            // SAFETY: Non-null `locked` is the out-parameter provided by the caller.
            unsafe { *locked = !visible };
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn overlay_set_locked(
        mgr: *mut IDiscordOverlayManager,
        locked: bool,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        if locked {
            overlay::close();
        } else {
            overlay::page("players", None);
        }
        let data = callback_data as usize;
        // SAFETY: `mgr` is the `OverlayManagerObj` vtable pointer returned by `IDiscordCore`.
        if let Some(core) = unsafe { core_of_mgr(mgr.cast::<OverlayManagerObj>(), |m| m.core) } {
            lock_sdk(&core.state, "discord.overlay").push_cb(move || {
                invoke_result(callback, data, DISCORD_RESULT_OK);
            });
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn overlay_open_activity_invite(
        mgr: *mut IDiscordOverlayManager,
        _action_type: i32,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        // SAFETY: `mgr` is the `OverlayManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<OverlayManagerObj>(), |m| m.core) }) else {
            return;
        };
        let connect = {
            let st = lock_sdk(&core.state, "discord.overlay");
            st.activity
                .as_ref()
                .map(|a| a.secret_join.clone())
                .unwrap_or_default()
        };
        overlay::invite_dialog(&connect, None);
        let data = callback_data as usize;
        lock_sdk(&core.state, "discord.overlay").push_cb(move || {
            invoke_result(callback, data, DISCORD_RESULT_OK);
        });
    }
}

ffi_fn! {
    unsafe extern "C" fn overlay_open_guild_invite(
        mgr: *mut IDiscordOverlayManager,
        _code: *const c_char,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let data = callback_data as usize;
        // SAFETY: `mgr` is the `OverlayManagerObj` vtable pointer returned by `IDiscordCore`.
        if let Some(core) = unsafe { core_of_mgr(mgr.cast::<OverlayManagerObj>(), |m| m.core) } {
            lock_sdk(&core.state, "discord.overlay").push_cb(move || {
                invoke_result(callback, data, DISCORD_RESULT_OK);
            });
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn overlay_open_voice_settings(
        mgr: *mut IDiscordOverlayManager,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let data = callback_data as usize;
        // SAFETY: `mgr` is the `OverlayManagerObj` vtable pointer returned by `IDiscordCore`.
        if let Some(core) = unsafe { core_of_mgr(mgr.cast::<OverlayManagerObj>(), |m| m.core) } {
            lock_sdk(&core.state, "discord.overlay").push_cb(move || {
                invoke_result(callback, data, DISCORD_RESULT_OK);
            });
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn overlay_init_drawing_dxgi(
        _mgr: *mut IDiscordOverlayManager,
        _swapchain: *mut c_void,
        _use_message_forwarding: bool,
    ) -> i32 {
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn overlay_on_present(_mgr: *mut IDiscordOverlayManager) {}
}

ffi_fn! {
    unsafe extern "C" fn overlay_forward_message(_mgr: *mut IDiscordOverlayManager, _msg: *mut c_void) {}
}

ffi_fn! {
    unsafe extern "C" fn overlay_key_event(
        _mgr: *mut IDiscordOverlayManager,
        _down: bool,
        _key_code: *const c_char,
        _variant: i32,
    ) {}
}

ffi_fn! {
    unsafe extern "C" fn overlay_char_event(
        _mgr: *mut IDiscordOverlayManager,
        _character: *const c_char,
    ) {}
}

ffi_fn! {
    unsafe extern "C" fn overlay_mouse_button_event(
        _mgr: *mut IDiscordOverlayManager,
        _down: u8,
        _click_count: i32,
        _which: i32,
        _x: i32,
        _y: i32,
    ) {}
}

ffi_fn! {
    unsafe extern "C" fn overlay_mouse_motion_event(
        _mgr: *mut IDiscordOverlayManager,
        _x: i32,
        _y: i32,
    ) {}
}

ffi_fn! {
    unsafe extern "C" fn overlay_ime_commit_text(
        _mgr: *mut IDiscordOverlayManager,
        _text: *const c_char,
    ) {}
}

ffi_fn! {
    unsafe extern "C" fn overlay_ime_set_composition(
        _mgr: *mut IDiscordOverlayManager,
        _text: *const c_char,
        _underlines: *mut super::super::abi::DiscordImeUnderline,
        _underlines_length: u32,
        _from: i32,
        _to: i32,
    ) {}
}

ffi_fn! {
    unsafe extern "C" fn overlay_ime_cancel_composition(_mgr: *mut IDiscordOverlayManager) {}
}

ffi_fn! {
    unsafe extern "C" fn overlay_set_ime_composition_range_callback(
        _mgr: *mut IDiscordOverlayManager,
        _data: *mut c_void,
        _cb: Option<unsafe extern "C" fn(*mut c_void, i32, i32, *mut DiscordRect, u32)>,
    ) {}
}

ffi_fn! {
    unsafe extern "C" fn overlay_set_ime_selection_bounds_callback(
        _mgr: *mut IDiscordOverlayManager,
        _data: *mut c_void,
        _cb: Option<unsafe extern "C" fn(*mut c_void, DiscordRect, DiscordRect, bool)>,
    ) {}
}

ffi_fn! {
    unsafe extern "C" fn overlay_is_point_inside_click_zone(
        _mgr: *mut IDiscordOverlayManager,
        _x: i32,
        _y: i32,
    ) -> bool {
        false
    }
}
