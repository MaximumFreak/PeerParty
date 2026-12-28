use super::*;

// ============================================================================
// IDiscordStoreManager (never unlocks SKUs or entitlements)
// ============================================================================

pub fn store_vtable() -> IDiscordStoreManager {
    IDiscordStoreManager {
        fetch_skus: store_fetch_skus,
        count_skus: store_count_skus,
        get_sku: store_get_sku,
        get_sku_at: store_get_sku_at,
        fetch_entitlements: store_fetch_entitlements,
        count_entitlements: store_count_entitlements,
        get_entitlement: store_get_entitlement,
        get_entitlement_at: store_get_entitlement_at,
        has_sku_entitlement: store_has_sku_entitlement,
        start_purchase: store_start_purchase,
    }
}

ffi_fn! {
    unsafe extern "C" fn store_fetch_skus(
        mgr: *mut IDiscordStoreManager,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let data = callback_data as usize;
        // SAFETY: `mgr` is the `StoreManagerObj` vtable pointer returned by `IDiscordCore`.
        if let Some(core) = unsafe { core_of_mgr(mgr.cast::<StoreManagerObj>(), |m| m.core) } {
            lock_sdk(&core.state, "discord.store").push_cb(move || {
                invoke_result(callback, data, DISCORD_RESULT_SERVICE_UNAVAILABLE);
            });
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn store_count_skus(_mgr: *mut IDiscordStoreManager, count: *mut i32) {
        if !count.is_null() {
            // SAFETY: Non-null `count` is the out-parameter provided by the caller.
            unsafe { *count = 0 };
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn store_get_sku(
        _mgr: *mut IDiscordStoreManager,
        _sku_id: DiscordSnowflake,
        _sku: *mut DiscordSku,
    ) -> i32 {
        DISCORD_RESULT_NOT_FOUND
    }
}

ffi_fn! {
    unsafe extern "C" fn store_get_sku_at(
        _mgr: *mut IDiscordStoreManager,
        _index: i32,
        _sku: *mut DiscordSku,
    ) -> i32 {
        DISCORD_RESULT_NOT_FOUND
    }
}

ffi_fn! {
    unsafe extern "C" fn store_fetch_entitlements(
        mgr: *mut IDiscordStoreManager,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let data = callback_data as usize;
        // SAFETY: `mgr` is the `StoreManagerObj` vtable pointer returned by `IDiscordCore`.
        if let Some(core) = unsafe { core_of_mgr(mgr.cast::<StoreManagerObj>(), |m| m.core) } {
            lock_sdk(&core.state, "discord.store").push_cb(move || {
                invoke_result(callback, data, DISCORD_RESULT_SERVICE_UNAVAILABLE);
            });
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn store_count_entitlements(
        _mgr: *mut IDiscordStoreManager,
        count: *mut i32,
    ) {
        if !count.is_null() {
            // SAFETY: Non-null `count` is the out-parameter provided by the caller.
            unsafe { *count = 0 };
        }
    }
}

ffi_fn! {
    unsafe extern "C" fn store_get_entitlement(
        _mgr: *mut IDiscordStoreManager,
        _entitlement_id: DiscordSnowflake,
        _entitlement: *mut DiscordEntitlement,
    ) -> i32 {
        DISCORD_RESULT_NOT_FOUND
    }
}

ffi_fn! {
    unsafe extern "C" fn store_get_entitlement_at(
        _mgr: *mut IDiscordStoreManager,
        _index: i32,
        _entitlement: *mut DiscordEntitlement,
    ) -> i32 {
        DISCORD_RESULT_NOT_FOUND
    }
}

ffi_fn! {
    unsafe extern "C" fn store_has_sku_entitlement(
        _mgr: *mut IDiscordStoreManager,
        _sku_id: DiscordSnowflake,
        has_entitlement: *mut bool,
    ) -> i32 {
        if has_entitlement.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: Non-null `has_entitlement` is the out-parameter provided by the caller.
        unsafe { *has_entitlement = false };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn store_start_purchase(
        mgr: *mut IDiscordStoreManager,
        _sku_id: DiscordSnowflake,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        let data = callback_data as usize;
        // SAFETY: `mgr` is the `StoreManagerObj` vtable pointer returned by `IDiscordCore`.
        if let Some(core) = unsafe { core_of_mgr(mgr.cast::<StoreManagerObj>(), |m| m.core) } {
            lock_sdk(&core.state, "discord.store").push_cb(move || {
                invoke_result(callback, data, DISCORD_RESULT_SERVICE_UNAVAILABLE);
            });
        }
    }
}

// ============================================================================
// IDiscordVoiceManager
// ============================================================================

pub fn voice_vtable() -> IDiscordVoiceManager {
    IDiscordVoiceManager {
        get_input_mode: voice_get_input_mode,
        set_input_mode: voice_set_input_mode,
        is_self_mute: voice_is_self_mute,
        set_self_mute: voice_set_self_mute,
        is_self_deaf: voice_is_self_deaf,
        set_self_deaf: voice_set_self_deaf,
        is_local_mute: voice_is_local_mute,
        set_local_mute: voice_set_local_mute,
        get_local_volume: voice_get_local_volume,
        set_local_volume: voice_set_local_volume,
    }
}

ffi_fn! {
    unsafe extern "C" fn voice_get_input_mode(
        mgr: *mut IDiscordVoiceManager,
        input_mode: *mut DiscordInputMode,
    ) -> i32 {
        if input_mode.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: `mgr` is the `VoiceManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<VoiceManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        // SAFETY: Non-null `input_mode` is the out-parameter provided by the caller.
        unsafe { *input_mode = lock_sdk(&core.state, "discord.voice").voice_input_mode };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn voice_set_input_mode(
        mgr: *mut IDiscordVoiceManager,
        input_mode: DiscordInputMode,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        // SAFETY: `mgr` is the `VoiceManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<VoiceManagerObj>(), |m| m.core) }) else {
            return;
        };
        let data = callback_data as usize;
        let mut st = lock_sdk(&core.state, "discord.voice");
        st.voice_input_mode = input_mode;
        st.push_cb(move || invoke_result(callback, data, DISCORD_RESULT_OK));
    }
}

ffi_fn! {
    unsafe extern "C" fn voice_is_self_mute(
        mgr: *mut IDiscordVoiceManager,
        mute: *mut bool,
    ) -> i32 {
        if mute.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: `mgr` is the `VoiceManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<VoiceManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        // SAFETY: Non-null `mute` is the out-parameter provided by the caller.
        unsafe { *mute = lock_sdk(&core.state, "discord.voice").voice_self_mute };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn voice_set_self_mute(
        mgr: *mut IDiscordVoiceManager,
        mute: bool,
    ) -> i32 {
        // SAFETY: `mgr` is the `VoiceManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<VoiceManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        lock_sdk(&core.state, "discord.voice").voice_self_mute = mute;
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn voice_is_self_deaf(
        mgr: *mut IDiscordVoiceManager,
        deaf: *mut bool,
    ) -> i32 {
        if deaf.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: `mgr` is the `VoiceManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<VoiceManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        // SAFETY: Non-null `deaf` is the out-parameter provided by the caller.
        unsafe { *deaf = lock_sdk(&core.state, "discord.voice").voice_self_deaf };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn voice_set_self_deaf(
        mgr: *mut IDiscordVoiceManager,
        deaf: bool,
    ) -> i32 {
        // SAFETY: `mgr` is the `VoiceManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<VoiceManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        lock_sdk(&core.state, "discord.voice").voice_self_deaf = deaf;
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn voice_is_local_mute(
        mgr: *mut IDiscordVoiceManager,
        user_id: DiscordSnowflake,
        mute: *mut bool,
    ) -> i32 {
        if mute.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: `mgr` is the `VoiceManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<VoiceManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let v = lock_sdk(&core.state, "discord.voice")
            .voice_local_mute
            .get(&user_id)
            .copied()
            .unwrap_or(false);
        // SAFETY: Non-null `mute` is the out-parameter provided by the caller.
        unsafe { *mute = v };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn voice_set_local_mute(
        mgr: *mut IDiscordVoiceManager,
        user_id: DiscordSnowflake,
        mute: bool,
    ) -> i32 {
        // SAFETY: `mgr` is the `VoiceManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<VoiceManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        lock_sdk(&core.state, "discord.voice").set_voice_local_mute(user_id, mute);
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn voice_get_local_volume(
        mgr: *mut IDiscordVoiceManager,
        user_id: DiscordSnowflake,
        volume: *mut u8,
    ) -> i32 {
        if volume.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: `mgr` is the `VoiceManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<VoiceManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let v = lock_sdk(&core.state, "discord.voice")
            .voice_local_volume
            .get(&user_id)
            .copied()
            .unwrap_or(100);
        // SAFETY: Non-null `volume` is the out-parameter provided by the caller.
        unsafe { *volume = v };
        DISCORD_RESULT_OK
    }
}

ffi_fn! {
    unsafe extern "C" fn voice_set_local_volume(
        mgr: *mut IDiscordVoiceManager,
        user_id: DiscordSnowflake,
        volume: u8,
    ) -> i32 {
        // SAFETY: `mgr` is the `VoiceManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<VoiceManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        lock_sdk(&core.state, "discord.voice").set_voice_local_volume(user_id, volume.min(200));
        DISCORD_RESULT_OK
    }
}

// ============================================================================
// IDiscordAchievementManager
// ============================================================================

pub fn achievement_vtable() -> IDiscordAchievementManager {
    IDiscordAchievementManager {
        set_user_achievement: ach_set,
        fetch_user_achievements: ach_fetch,
        count_user_achievements: ach_count,
        get_user_achievement: ach_get,
        get_user_achievement_at: ach_get_at,
    }
}

ffi_fn! {
    unsafe extern "C" fn ach_set(
        mgr: *mut IDiscordAchievementManager,
        achievement_id: DiscordSnowflake,
        percent_complete: u8,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        // SAFETY: `mgr` is the `AchievementManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<super::super::state::AchievementManagerObj>(), |m| m.core) }) else {
            return;
        };
        let data = callback_data as usize;
        let pct = percent_complete.min(100);
        let mut st = lock_sdk(&core.state, "discord.ach");
        st.insert_achievement(achievement_id, (pct, String::new()));
        st.push_cb(move || invoke_result(callback, data, DISCORD_RESULT_OK));
    }
}

ffi_fn! {
    unsafe extern "C" fn ach_fetch(
        mgr: *mut IDiscordAchievementManager,
        callback_data: *mut c_void,
        callback: ResultCallback,
    ) {
        // SAFETY: `mgr` is the `AchievementManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<super::super::state::AchievementManagerObj>(), |m| m.core) }) else {
            return;
        };
        let data = callback_data as usize;
        lock_sdk(&core.state, "discord.ach").push_cb(move || {
            invoke_result(callback, data, DISCORD_RESULT_OK);
        });
    }
}

ffi_fn! {
    unsafe extern "C" fn ach_count(mgr: *mut IDiscordAchievementManager, count: *mut i32) {
        if count.is_null() {
            return;
        }
        // SAFETY: `mgr` is the `AchievementManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<super::super::state::AchievementManagerObj>(), |m| m.core) }) else {
            // SAFETY: Non-null `count` is the out-parameter provided by the caller.
            unsafe { *count = 0 };
            return;
        };
        // SAFETY: Non-null `count` is the out-parameter provided by the caller.
        unsafe { *count = lock_sdk(&core.state, "discord.ach").achievements.len() as i32 };
    }
}

unsafe fn write_achievement_out(
    achievement_id: DiscordSnowflake,
    pct: u8,
    unlocked_at: &str,
    out: *mut DiscordUserAchievement,
) -> i32 {
    let mut a = DiscordUserAchievement {
        user_id: my_user_id(),
        achievement_id,
        percent_complete: pct,
        ..Default::default()
    };
    write_fixed_cstr(&mut a.unlocked_at, unlocked_at);
    // SAFETY: Caller verified `out` is non-null and valid for writes.
    unsafe { *out = a };
    DISCORD_RESULT_OK
}

ffi_fn! {
    unsafe extern "C" fn ach_get(
        mgr: *mut IDiscordAchievementManager,
        achievement_id: DiscordSnowflake,
        out: *mut DiscordUserAchievement,
    ) -> i32 {
        if out.is_null() {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: `mgr` is the `AchievementManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<super::super::state::AchievementManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let st = lock_sdk(&core.state, "discord.ach");
        let Some((pct, unlocked_at)) = st.achievements.get(&achievement_id) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        // SAFETY: `out` was verified non-null above.
        unsafe { write_achievement_out(achievement_id, *pct, unlocked_at, out) }
    }
}

ffi_fn! {
    unsafe extern "C" fn ach_get_at(
        mgr: *mut IDiscordAchievementManager,
        index: i32,
        out: *mut DiscordUserAchievement,
    ) -> i32 {
        if out.is_null() || index < 0 {
            return DISCORD_RESULT_INVALID_PAYLOAD;
        }
        // SAFETY: `mgr` is the `AchievementManagerObj` vtable pointer returned by `IDiscordCore`.
        let Some(core) = (unsafe { core_of_mgr(mgr.cast::<super::super::state::AchievementManagerObj>(), |m| m.core) }) else {
            return DISCORD_RESULT_INTERNAL_ERROR;
        };
        let st = lock_sdk(&core.state, "discord.ach");
        let Some((aid, (pct, unlocked_at))) = st.achievements.iter().nth(index as usize) else {
            return DISCORD_RESULT_NOT_FOUND;
        };
        // SAFETY: `out` was verified non-null above.
        unsafe { write_achievement_out(*aid, *pct, unlocked_at, out) }
    }
}
