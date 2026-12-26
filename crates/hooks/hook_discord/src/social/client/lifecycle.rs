#![expect(non_snake_case, reason = "vendor C ABI PascalCase naming")]

use super::*;

// ============================================================================
// Client Lifecycle
// ============================================================================

pub(super) fn init_client_common(client: *mut Discord_Client) {
    if client.is_null() {
        return;
    }
    let state = Arc::new(Mutex::new("discord.social.state", SocialState::new()));
    set_active_social(Arc::clone(&state));
    // SAFETY: Caller passed a valid non-null `Discord_Client` pointer for initialization.
    unsafe { (*client).opaque = box_opaque(ClientHandle(state)) };
    log!("discord-social: created local Discord_Client");
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_Init(client: *mut Discord_Client) {
        init_client_common(client);
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_InitWithBases(
        client: *mut Discord_Client,
        _api_base: Discord_String,
        _web_base: Discord_String,
    ) {
        init_client_common(client);
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_InitWithOptions(
        client: *mut Discord_Client,
        _options: *mut Discord_ClientCreateOptions,
    ) {
        init_client_common(client);
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_Drop(client: *mut Discord_Client) {
        if client.is_null() {
            return;
        }
        // SAFETY: `client` is valid and non-null.
        let state = unsafe {
            let ptr = (*client).opaque;
            ref_opaque::<ClientHandle>(ptr).map(|h| h.0.clone())
        };
        // SAFETY: `client.opaque` was created by `box_opaque::<ClientHandle>` in
        // `init_client_common`; `drop_opaque` removes it from `LIVE_OPAQUES`, nulls the
        // field, and drops the `ClientHandle` at most once.
        unsafe { crate::social::handles::drop_opaque::<ClientHandle>(&raw mut (*client).opaque) };
        let Some(state) = state else {
            return;
        };
        let (lan_ids, _dropped_queue): (Vec<String>, Vec<_>) = {
            let mut st = lock_social(&state, "discord.social.drop");
            let q = st.queue.drain(..).collect();
            let ids = st.lobbies.values().map(|l| l.lan_id.clone()).collect();
            (ids, q)
        };
        drop(_dropped_queue);
        if let Some(lan_ref) = lan() {
            for id in lan_ids {
                let _ = lan_ref.leave(&id);
            }
        }
        if clear_active_social_if(&state) {
            net::set_presence("discord", Vec::new());
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetApplicationId(
        client: *mut Discord_Client,
        application_id: u64,
    ) {
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.appid").application_id = application_id;
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetApplicationId(client: *mut Discord_Client) -> u64 {
        client_state(client)
            .map_or(0, |s| lock_social(&s, "discord.social.appid").application_id)
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_Connect(client: *mut Discord_Client) {
        let Some(state) = client_state(client) else {
            return;
        };
        let mut st = lock_social(&state, "discord.social.connect");
        st.authenticated = true;
        st.status = CLIENT_STATUS_READY;
        st.refresh_relationships();
        if lan().is_some() {
            st.publish_presence();
        }
        if let Some(cb) = st.on_status_changed.clone()
            && let Some(f) = cb.func
        {
            // SAFETY: `f` is the registered C callback invoked with its paired `user_data`.
            st.push_cb(move || unsafe {
                f(CLIENT_STATUS_READY, CLIENT_ERROR_NONE, 0, cb.user_data());
            });
        }
        if let Some(cb) = st.on_relationship_groups_updated.clone()
            && let Some(f) = cb.func
        {
            let me = my_social_user_id();
            // SAFETY: `f` is the registered C callback invoked with its paired `user_data`.
            st.push_cb(move || unsafe { f(me, cb.user_data()) });
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_Disconnect(client: *mut Discord_Client) {
        let Some(state) = client_state(client) else {
            return;
        };
        let mut st = lock_social(&state, "discord.social.disconnect");
        st.status = CLIENT_STATUS_DISCONNECTED;
        if let Some(cb) = st.on_status_changed.clone()
            && let Some(f) = cb.func
        {
            // SAFETY: `f` is the registered C callback invoked with its paired `user_data`.
            st.push_cb(move || unsafe {
                f(
                    CLIENT_STATUS_DISCONNECTED,
                    CLIENT_ERROR_NONE,
                    0,
                    cb.user_data(),
                );
            });
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetStatus(client: *mut Discord_Client) -> i32 {
        client_state(client).map_or(CLIENT_STATUS_DISCONNECTED, |s| {
            lock_social(&s, "discord.social.status").status
        })
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetStatusChangedCallback(
        client: *mut Discord_Client,
        cb: StatusChangedCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = Arc::new(CallbackBox::new(cb, free, ud));
        let _old = client_state(client)
            .and_then(|state| lock_social(&state, "discord.social.cb").on_status_changed.replace(boxed));
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetHttpRequestTimeout(
        _client: *mut Discord_Client,
        _ms: i32,
    ) {
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetLogDir(
        _client: *mut Discord_Client,
        _path: Discord_String,
        _min_severity: i32,
    ) -> bool {
        true
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetVoiceLogDir(
        _client: *mut Discord_Client,
        _path: Discord_String,
        _min_severity: i32,
    ) {
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_AddLogCallback(
        client: *mut Discord_Client,
        cb: LogCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
        _min_severity: i32,
    ) {
        let boxed = Arc::new(CallbackBox::new(cb, free, ud));
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.log").on_log.push(boxed);
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_AddVoiceLogCallback(
        client: *mut Discord_Client,
        cb: LogCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
        _min_severity: i32,
    ) {
        let boxed = Arc::new(CallbackBox::new(cb, free, ud));
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.log").on_log.push(boxed);
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_OpenConnectedGamesSettingsInDiscord(
        client: *mut Discord_Client,
        cb: ResultCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        queue_result_cb(client, cb, free, ud, ClientResultData::ok());
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_IsDiscordAppInstalled(
        client: *mut Discord_Client,
        cb: BoolCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        let run = move || {
            if let Some(f) = boxed.func {
                // SAFETY: `f` is the caller-supplied C callback invoked with its paired `user_data`.
                unsafe { f(true, boxed.user_data()) };
            }
        };
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.installed").push_cb(run);
        } else {
            run();
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetGameWindowPid(
        _client: *mut Discord_Client,
        _pid: i32,
    ) {
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetThreadPriority(
        _client: *mut Discord_Client,
        _thread: i32,
        _priority: i32,
    ) {
    }
}

// ============================================================================
// Auth & Provisional Accounts
// ============================================================================

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_CreateAuthorizationCodeVerifier(
        _client: *mut Discord_Client,
        out: *mut Discord_AuthorizationCodeVerifier,
    ) {
        let verifier = AuthCodeVerifierData {
            challenge: AuthCodeChallengeData {
                method: AUTH_CHALLENGE_S256,
                challenge: "peerparty-pkce-challenge".into(),
            },
            verifier: "peerparty-pkce-verifier".into(),
        };
        // SAFETY: Caller passed a valid `out` handle pointer (checked for null inside `write_handle`).
        unsafe { write_handle(out, verifier, |dst, p| dst.opaque = p) };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_Authorize(
        client: *mut Discord_Client,
        _args: *mut Discord_AuthorizationArgs,
        cb: AuthorizationCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        let run = move || {
            if let Some(f) = boxed.func {
                let mut res = Discord_ClientResult {
                    opaque: box_opaque(ClientResultData::ok()),
                };
                // SAFETY: `f` is the caller-supplied C callback; borrowed strings live for the duration of the call.
                unsafe {
                    f(
                        &mut res,
                        borrowed_string("peerparty-auth-code"),
                        borrowed_string("http://127.0.0.1/callback"),
                        boxed.user_data(),
                    );
                }
            }
        };
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.auth").push_cb(run);
        } else {
            run();
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_AbortAuthorize(_client: *mut Discord_Client) {}
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_AbortGetTokenFromDevice(_client: *mut Discord_Client) {}
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_CloseAuthorizeDeviceScreen(
        _client: *mut Discord_Client,
    ) {
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_OpenAuthorizeDeviceScreen(
        _client: *mut Discord_Client,
        _client_id: u64,
        _user_code: Discord_String,
    ) {
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetToken(
        client: *mut Discord_Client,
        application_id: u64,
        _code: Discord_String,
        _verifier: Discord_String,
        _redirect_uri: Discord_String,
        cb: TokenExchangeCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            let mut st = lock_social(&state, "discord.social.token");
            if application_id != 0 {
                st.application_id = application_id;
            }
            st.authenticated = true;
            st.push_cb(move || call_token_exchange_cb(boxed, String::new()));
        } else {
            call_token_exchange_cb(boxed, String::new());
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetTokenFromDevice(
        client: *mut Discord_Client,
        args: *mut Discord_DeviceAuthorizationArgs,
        cb: TokenExchangeCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let scopes = (!args.is_null())
            // SAFETY: Non-null `args` points to a valid `Discord_DeviceAuthorizationArgs` handle.
            .then(|| unsafe { ref_opaque::<super::super::state::DeviceAuthorizationArgsData>((*args).opaque) })
            .flatten()
            .map(|a| a.scopes.clone())
            .unwrap_or_default();
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            let mut st = lock_social(&state, "discord.social.token");
            st.authenticated = true;
            st.push_cb(move || call_token_exchange_cb(boxed, scopes));
        } else {
            call_token_exchange_cb(boxed, scopes);
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetProvisionalToken(
        client: *mut Discord_Client,
        application_id: u64,
        _external_auth_type: i32,
        _external_auth_token: Discord_String,
        cb: TokenExchangeCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            let mut st = lock_social(&state, "discord.social.token");
            if application_id != 0 {
                st.application_id = application_id;
            }
            st.authenticated = true;
            st.push_cb(move || call_token_exchange_cb(boxed, String::new()));
        } else {
            call_token_exchange_cb(boxed, String::new());
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetTokenFromProvisionalMerge(
        client: *mut Discord_Client,
        application_id: u64,
        _code: Discord_String,
        _verifier: Discord_String,
        _redirect_uri: Discord_String,
        _ext_type: i32,
        _ext_token: Discord_String,
        cb: TokenExchangeCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            let mut st = lock_social(&state, "discord.social.token");
            if application_id != 0 {
                st.application_id = application_id;
            }
            st.authenticated = true;
            st.push_cb(move || call_token_exchange_cb(boxed, String::new()));
        } else {
            call_token_exchange_cb(boxed, String::new());
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetTokenFromDeviceProvisionalMerge(
        client: *mut Discord_Client,
        _args: *mut Discord_DeviceAuthorizationArgs,
        _ext_type: i32,
        _ext_token: Discord_String,
        cb: TokenExchangeCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            let mut st = lock_social(&state, "discord.social.token");
            st.authenticated = true;
            st.push_cb(move || call_token_exchange_cb(boxed, String::new()));
        } else {
            call_token_exchange_cb(boxed, String::new());
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_RefreshToken(
        client: *mut Discord_Client,
        application_id: u64,
        _refresh_token: Discord_String,
        cb: TokenExchangeCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        if let Some(state) = client_state(client) {
            let mut st = lock_social(&state, "discord.social.token");
            if application_id != 0 {
                st.application_id = application_id;
            }
            st.authenticated = true;
            st.push_cb(move || call_token_exchange_cb(boxed, String::new()));
        } else {
            call_token_exchange_cb(boxed, String::new());
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_ExchangeChildToken(
        client: *mut Discord_Client,
        _parent_token: Discord_String,
        _child_app_id: u64,
        cb: ExchangeChildTokenCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        let run = move || {
            if let Some(f) = boxed.func {
                let mut res = Discord_ClientResult {
                    opaque: box_opaque(ClientResultData::ok()),
                };
                // SAFETY: `f` is the caller-supplied C callback; borrowed strings live for the duration of the call.
                unsafe {
                    f(
                        &mut res,
                        borrowed_string("peerparty-social-child-token"),
                        AUTH_TOKEN_BEARER,
                        86_400,
                        borrowed_string("openid sdk.social_layer"),
                        boxed.user_data(),
                    );
                }
            }
        };
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.token").push_cb(run);
        } else {
            run();
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_RevokeToken(
        client: *mut Discord_Client,
        _application_id: u64,
        _token: Discord_String,
        cb: ResultCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.token").authenticated = false;
        }
        queue_result_cb(client, cb, free, ud, ClientResultData::ok());
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_UpdateToken(
        client: *mut Discord_Client,
        _token_type: i32,
        _token: Discord_String,
        cb: ResultCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.token").authenticated = true;
        }
        queue_result_cb(client, cb, free, ud, ClientResultData::ok());
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_IsAuthenticated(client: *mut Discord_Client) -> bool {
        client_state(client).is_some_and(|s| {
            let st = lock_social(&s, "discord.social.auth");
            st.authenticated || st.status == CLIENT_STATUS_READY
        })
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_FetchCurrentUser(
        client: *mut Discord_Client,
        _token_type: i32,
        _token: Discord_String,
        cb: FetchCurrentUserCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        let (uid, name) = if let Some(state) = client_state(client) {
            let u = lock_social(&state, "discord.social.user").current_user();
            (u.id, u.display_name)
        } else {
            (my_social_user_id(), crate::discord::state::my_username())
        };
        let run = move || {
            if let Some(f) = boxed.func {
                let mut res = Discord_ClientResult {
                    opaque: box_opaque(ClientResultData::ok()),
                };
                // SAFETY: `f` is the caller-supplied C callback; `borrowed_string(&name)` lives for the call.
                unsafe { f(&mut res, uid, borrowed_string(&name), boxed.user_data()) };
            }
        };
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.user").push_cb(run);
        } else {
            run();
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetCurrentUser(
        client: *mut Discord_Client,
        out: *mut Discord_UserHandle,
    ) {
        let user = if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.user").current_user()
        } else {
            super::super::state::UserData::local(None, super::super::abi::STATUS_ONLINE, None)
        };
        // SAFETY: Caller passed a valid `out` handle pointer (checked for null inside `write_handle`).
        unsafe { write_handle(out, user, |dst, p| dst.opaque = p) };
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetCurrentUserV2(
        client: *mut Discord_Client,
        out: *mut Discord_UserHandle,
    ) -> bool {
        let Some(state) = client_state(client) else {
            return false;
        };
        let user = lock_social(&state, "discord.social.user").current_user();
        // SAFETY: Caller passed a valid `out` handle pointer (checked for null inside `write_handle`).
        unsafe { write_handle(out, user, |dst, p| dst.opaque = p) };
        true
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_GetDiscordClientConnectedUser(
        client: *mut Discord_Client,
        _application_id: u64,
        cb: GetConnectedUserCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = CallbackBox::new(cb, free, ud);
        let user = if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.user").current_user()
        } else {
            super::super::state::UserData::local(None, super::super::abi::STATUS_ONLINE, None)
        };
        let run = move || {
            if let Some(f) = boxed.func {
                let mut res = Discord_ClientResult {
                    opaque: box_opaque(ClientResultData::ok()),
                };
                let mut u = Discord_UserHandle {
                    opaque: box_opaque(user),
                };
                // SAFETY: `f` is the caller-supplied C callback expecting valid result and user handle pointers.
                unsafe { f(&mut res, &mut u, boxed.user_data()) };
            }
        };
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.user").push_cb(run);
        } else {
            run();
        }
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_UpdateProvisionalAccountDisplayName(
        client: *mut Discord_Client,
        name: Discord_String,
        cb: ResultCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let display = read_string(name);
        if let Some(state) = client_state(client) {
            lock_social(&state, "discord.social.provisional").provisional_display_name =
                (!display.is_empty()).then_some(display);
        }
        queue_result_cb(client, cb, free, ud, ClientResultData::ok());
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_ProvisionalUserMergeCompleted(
        _client: *mut Discord_Client,
        _success: bool,
    ) {
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_UnmergeIntoProvisionalAccount(
        client: *mut Discord_Client,
        _app_id: u64,
        _ext_type: i32,
        _ext_token: Discord_String,
        cb: ResultCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        queue_result_cb(client, cb, free, ud, ClientResultData::ok());
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_RegisterAuthorizeRequestCallback(
        client: *mut Discord_Client,
        cb: VoidCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = Arc::new(CallbackBox::new(cb, free, ud));
        let _old = client_state(client)
            .and_then(|state| lock_social(&state, "discord.social.cb").on_authorize_request.replace(boxed));
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_RemoveAuthorizeRequestCallback(
        client: *mut Discord_Client,
    ) {
        let _old = client_state(client)
            .and_then(|state| lock_social(&state, "discord.social.cb").on_authorize_request.take());
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetAuthorizeDeviceScreenClosedCallback(
        client: *mut Discord_Client,
        cb: VoidCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = Arc::new(CallbackBox::new(cb, free, ud));
        let _old = client_state(client)
            .and_then(|state| lock_social(&state, "discord.social.cb").on_authorize_device_closed.replace(boxed));
    }
}

ffi_fn! {
    pub unsafe extern "C" fn Discord_Client_SetTokenExpirationCallback(
        client: *mut Discord_Client,
        cb: VoidCb,
        free: Discord_FreeFn,
        ud: *mut c_void,
    ) {
        let boxed = Arc::new(CallbackBox::new(cb, free, ud));
        let _old = client_state(client)
            .and_then(|state| lock_social(&state, "discord.social.cb").on_token_expiration.replace(boxed));
    }
}
