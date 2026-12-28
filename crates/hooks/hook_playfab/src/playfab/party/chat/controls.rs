use super::*;

fn local_ref(s: &State, chat: usize) -> Result<&Chat, u32> {
    match s.chats.get(&chat) {
        Some(c) if c.peer.is_none() => Ok(c),
        Some(_) => Err(E_BAD_ARG),
        None => Err(E_BAD_HANDLE),
    }
}

fn local_mut(s: &mut State, chat: usize) -> Result<&mut Chat, u32> {
    match s.chats.get_mut(&chat) {
        Some(c) if c.peer.is_none() => Ok(c),
        Some(_) => Err(E_BAD_ARG),
        None => Err(E_BAD_HANDLE),
    }
}

fn remote_ref(s: &State, target: usize) -> Result<&Chat, u32> {
    match s.chats.get(&target) {
        Some(c) if c.peer.is_some() => Ok(c),
        Some(_) => Err(E_BAD_ARG),
        None => Err(E_BAD_HANDLE),
    }
}

/// `target` must be a remote chat control: bad handle if unknown, bad argument if local.
fn check_remote(s: &State, target: usize) -> Result<(), u32> {
    remote_ref(s, target).map(|_| ())
}

macro_rules! try_party {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(code) => return code,
        }
    };
}

/// # Safety
/// If `count` or `out` is non-null, it must be valid for writing.
unsafe fn give_list(s: &mut State, items: Vec<usize>, count: *mut u32, out: *mut usize) -> u32 {
    let (n, p) = s.list(items);
    // SAFETY: Caller guarantees `count` and `out` are valid for writes if non-null.
    unsafe {
        put(count, n);
        put(out, p);
    }
    OK
}

/// # Safety
/// If `out` is non-null, it must be valid for writing a `T`.
unsafe fn local_get<T>(chat: usize, out: *mut T, f: impl FnOnce(&Chat) -> T) -> u32 {
    let mut s = crate::playfab::lock_sdk(&STATE, "playfab.party.state");
    let c = try_party!(local_mut(&mut s, chat));
    // SAFETY: Caller guarantees `out` is valid for writes if non-null.
    unsafe { put(out, f(c)) };
    OK
}

/// # Safety
/// If `out` is non-null, it must be valid for writing a `T`.
unsafe fn local_remote_get<T>(
    chat: usize,
    target: usize,
    out: *mut T,
    f: impl FnOnce(&Chat) -> T,
) -> u32 {
    let mut s = crate::playfab::lock_sdk(&STATE, "playfab.party.state");
    try_party!(check_remote(&s, target));
    let c = try_party!(local_mut(&mut s, chat));
    // SAFETY: Caller guarantees `out` is valid for writes if non-null.
    unsafe { put(out, f(c)) };
    OK
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `count` or `out` is non-null, it must be valid for writing.
    pub(super) unsafe extern "system" fn get_chat_controls(_0: usize, count: *mut u32, out: *mut usize) -> u32 {
        let mut s = crate::playfab::lock_sdk(&STATE, "playfab.party.state");
        let all: Vec<usize> = s.chat_order.iter().copied().filter(|h| s.chats.contains_key(h) && !s.forgotten(*h)).collect();
        // SAFETY: Caller guarantees `count` and `out` are valid for writes if non-null.
        unsafe { give_list(&mut s, all, count, out) }
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `count` or `out` is non-null, it must be valid for writing.
    pub(super) unsafe extern "system" fn device_get_chat_controls(device: usize, count: *mut u32, out: *mut usize) -> u32 {
        let mut s = crate::playfab::lock_sdk(&STATE, "playfab.party.state");
        if !s.devices.contains_key(&device) {
            return E_BAD_HANDLE;
        }
        let local = device == s.local_device;
        let mine: Vec<usize> = s
            .chat_order
            .iter()
            .copied()
            .filter(|h| {
                s.chats.get(h).is_some_and(|c| if local { c.peer.is_none() } else { c.device == device }) && !s.forgotten(*h)
            })
            .collect();
        // SAFETY: Caller guarantees `count` and `out` are valid for writes if non-null.
        unsafe { give_list(&mut s, mine, count, out) }
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `count` or `out` is non-null, it must be valid for writing.
    pub(super) unsafe extern "system" fn network_get_chat_controls(net: usize, count: *mut u32, out: *mut usize) -> u32 {
        let mut s = crate::playfab::lock_sdk(&STATE, "playfab.party.state");
        let Some(n) = s.networks.get(&net) else {
            return E_BAD_HANDLE;
        };
        let mut all = n.local_chats.clone();
        all.extend(n.chats.iter().copied());
        // SAFETY: Caller guarantees `count` and `out` are valid for writes if non-null.
        unsafe { give_list(&mut s, all, count, out) }
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `language` is non-null, it must point to a readable NUL-terminated C string;
    /// if `out` is non-null, it must be valid for writing a `usize`.
    pub(super) unsafe extern "system" fn create_chat_control(
        device: usize,
        user: usize,
        language: *const c_char,
        async_id: usize,
        out: *mut usize,
    ) -> u32 {
        // SAFETY: Caller guarantees `language` is a readable C string if non-null.
        let language = unsafe { text(language) };
        let mut s = crate::playfab::lock_sdk(&STATE, "playfab.party.state");
        if device != s.local_device || device == 0 {
            return E_BAD_HANDLE;
        }
        let Some(u) = s.users.get(&user) else {
            return E_BAD_HANDLE;
        };
        if language.len() > MAX_LANGUAGE {
            return E_BAD_ARG;
        }
        if s.chats.iter().any(|(h, c)| c.peer.is_none() && c.user == user && !s.forgotten(*h)) {
            return E_BAD_ARG;
        }
        let entity = u.entity.to_string_lossy().into_owned();
        let language = if language.is_empty() { default_language() } else { language };
        let h = handle();
        s.chats.insert(h, Chat::new(device, None, user, &entity, &language));
        s.chat_order.push(h);
        s.chat_used = true;
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { put(out, h) };
        s.push_with(
            CreateChatCompleted {
                ty: CREATE_CHAT_CONTROL_COMPLETED,
                result: SUCCEEDED,
                detail: 0,
                device,
                user,
                language: 0,
                async_id,
                chat: h,
            },
            Vec::new(),
            Vec::new(),
            Some(cstring(&language)),
            |c, _, _, t| c.language = t,
        );
        s.push(ChatCreated {
            ty: CHAT_CONTROL_CREATED,
            chat: h,
        });
        log!("party-lan chat control for {entity} ({language})");
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) extern "system" fn destroy_chat_control(device: usize, chat: usize, async_id: usize) -> u32 {
        let mut s = crate::playfab::lock_sdk(&STATE, "playfab.party.state");
        if device != s.local_device || s.forgotten(chat) {
            return E_BAD_HANDLE;
        }
        let networks = try_party!(local_mut(&mut s, chat)).networks.clone();
        if let Some(lan) = net::lan() {
            for net in networks {
                s.disconnect_chat(lan, net, chat, REASON_REQUESTED);
            }
        }
        let mut canceled = Vec::new();
        for (&net, n) in s.networks.iter_mut() {
            n.pending_chats.retain(|&(c, id)| {
                if c == chat {
                    canceled.push((net, id));
                    false
                } else {
                    true
                }
            });
        }
        for (net, connect_async) in canceled {
            s.push(ConnectChatCompleted {
                ty: CONNECT_CHAT_CONTROL_COMPLETED,
                result: CANCELED_BY_TITLE,
                detail: 0,
                network: net,
                chat,
                async_id: connect_async,
            });
        }
        s.push(DestroyChatCompleted {
            ty: DESTROY_CHAT_CONTROL_COMPLETED,
            result: SUCCEEDED,
            detail: 0,
            device,
            chat,
            async_id,
        });
        s.push(ChatDestroyed {
            ty: CHAT_CONTROL_DESTROYED,
            chat,
            reason: REASON_REQUESTED,
            detail: 0,
        });
        s.forget.push(chat);
        let streams: Vec<usize> = s.streams.iter().filter(|(_, st)| st.chat == chat).map(|(h, _)| *h).collect();
        s.forget.extend(streams);
        log!("party-lan chat control destroyed");
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) extern "system" fn connect_chat_control(net: usize, chat: usize, async_id: usize) -> u32 {
        let Some(lan) = net::lan() else {
            return E_UNSUPPORTED;
        };
        let mut s = crate::playfab::lock_sdk(&STATE, "playfab.party.state");
        try_party!(local_mut(&mut s, chat));
        if s.forgotten(chat) || s.forgotten(net) {
            return E_BAD_HANDLE;
        }
        let Some(n) = s.networks.get_mut(&net) else {
            return E_BAD_HANDLE;
        };
        if n.local_chats.contains(&chat) || n.pending_chats.iter().any(|(c, _)| *c == chat) {
            return E_BAD_ARG;
        }
        if n.connected {
            s.connect_chat(lan, net, chat, async_id);
        } else {
            n.pending_chats.push((chat, async_id));
        }
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) extern "system" fn disconnect_chat_control(net: usize, chat: usize, async_id: usize) -> u32 {
        let Some(lan) = net::lan() else {
            return E_UNSUPPORTED;
        };
        let mut s = crate::playfab::lock_sdk(&STATE, "playfab.party.state");
        try_party!(local_mut(&mut s, chat));
        if s.forgotten(chat) || s.forgotten(net) {
            return E_BAD_HANDLE;
        }
        let Some(n) = s.networks.get_mut(&net) else {
            return E_BAD_HANDLE;
        };
        let mut canceled = Vec::new();
        n.pending_chats.retain(|&(c, id)| {
            if c == chat {
                canceled.push(id);
                false
            } else {
                true
            }
        });
        if !canceled.is_empty() {
            for connect_async in canceled {
                s.push(ConnectChatCompleted {
                    ty: CONNECT_CHAT_CONTROL_COMPLETED,
                    result: CANCELED_BY_TITLE,
                    detail: 0,
                    network: net,
                    chat,
                    async_id: connect_async,
                });
            }
        } else if n.local_chats.contains(&chat) {
            s.disconnect_chat(lan, net, chat, REASON_REQUESTED);
        } else {
            return E_BAD_ARG;
        }
        s.push(ConnectChatCompleted {
            ty: DISCONNECT_CHAT_CONTROL_COMPLETED,
            result: SUCCEEDED,
            detail: 0,
            network: net,
            chat,
            async_id,
        });
        OK
    }
}

crate::playfab::pf_getter! {
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `usize`.
    pub(super) get_local_user(chat: usize, out: *mut usize) -> u32 =>
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { local_get(chat, out, |c| c.user) };
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `u32`.
    pub(super) get_permissions(chat: usize, target: usize, out: *mut u32) -> u32 =>
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { local_remote_get(chat, target, out, |c| c.permissions.get(&target).copied().unwrap_or(0)) };
}

crate::sys::ffi::ffi_fn! {
    pub(super) extern "system" fn set_permissions(chat: usize, target: usize, permissions: u32) -> u32 {
        let mut s = crate::playfab::lock_sdk(&STATE, "playfab.party.state");
        if s.forgotten(chat) || s.forgotten(target) {
            return E_BAD_HANDLE;
        }
        try_party!(check_remote(&s, target));
        if permissions & !ALL_PERMISSIONS != 0 {
            return E_BAD_ARG;
        }
        try_party!(local_mut(&mut s, chat)).permissions.insert(target, permissions);
        trace("PartyChatControlSetPermissions", || format!("{permissions:#x}"));
        s.apply_all();
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// `chat_text` must be a readable NUL-terminated UTF-8 C string; non-empty `targets`
    /// and `buffers` arrays must be readable for `target_count` and `buffer_count` entries,
    /// and each non-empty `DataBuffer` slice must be readable.
    pub(super) unsafe extern "system" fn send_text(
        chat: usize,
        target_count: u32,
        targets: *const usize,
        chat_text: *const c_char,
        buffer_count: u32,
        buffers: *const DataBuffer,
    ) -> u32 {
        let Some(lan) = net::lan() else {
            return E_UNSUPPORTED;
        };
        if chat_text.is_null()
            || (target_count > 0 && targets.is_null())
            || (buffer_count > 0 && buffers.is_null())
            || target_count > MAX_TEXT_TARGETS
            || buffer_count > MAX_TEXT_BUFFERS
        {
            return E_BAD_ARG;
        }
        // Chat text is UTF-8 of any length up to Party's limit (text() is for ASCII ids).
        // SAFETY: Checked non-null; caller guarantees `chat_text` is a readable C string.
        let Some(cstr) = (unsafe { crate::sys::ffi::bounded_cstr(chat_text, MAX_TEXT * 4 + 1) }) else {
            return E_BAD_ARG;
        };
        let message = cstr.to_string_lossy().into_owned();
        if message.chars().count() > MAX_TEXT {
            return E_BAD_ARG;
        }
        // SAFETY: Caller guarantees `buffers` holds at least `buffer_count` readable `DataBuffer`s.
        let Some(bufs) = (unsafe {
            crate::sys::ffi::read_unaligned_vec(buffers, buffer_count as usize, MAX_TEXT_BUFFERS as usize)
        }) else {
            return E_BAD_ARG;
        };
        let total = bufs
            .iter()
            .fold(0usize, |acc, b| acc.saturating_add(b.len as usize))
            .min(MAX_TEXT_DATA);
        let mut data = Vec::with_capacity(total);
        for b in bufs {
            // SAFETY: Caller guarantees each `DataBuffer` slice is readable for `b.len` bytes.
            let Some(chunk) = (unsafe {
                crate::sys::ffi::bounded_bytes(
                    b.buffer as *const u8,
                    b.len as usize,
                    MAX_TEXT_DATA.saturating_sub(data.len()),
                )
            }) else {
                return E_BAD_ARG;
            };
            data.extend_from_slice(chunk);
        }
        // SAFETY: Caller guarantees `targets` holds at least `target_count` readable handles.
        let Some(targets) = (unsafe {
            crate::sys::ffi::read_unaligned_vec(targets, target_count as usize, MAX_TEXT_TARGETS as usize)
        }) else {
            return E_BAD_ARG;
        };
        let s = crate::playfab::lock_sdk(&STATE, "playfab.party.state");
        if s.forgotten(chat) {
            return E_BAD_HANDLE;
        }
        let my_networks = &try_party!(local_ref(&s, chat)).networks;
        // Every target has to be a remote chat control (Party fails the call otherwise).
        for t in &targets {
            try_party!(check_remote(&s, *t));
        }
        let msg = encode_text(&message, &data);
        let mut sent = 0;
        for t in &targets {
            let Some(c) = s.chats.get(t) else { continue };
            let Some(peer) = c.peer else { continue };
            // Through the first network both are in; none in common means not delivered.
            let Some(net) = my_networks.iter().find(|n| c.networks.contains(n)) else { continue };
            let Some(n) = s.networks.get(net) else { continue };
            let room = room_of(&n.guid);
            if voice::send_data_to(lan, &room, &[peer], &msg) {
                sent += 1;
            }
        }
        trace("PartyChatControlSendText", || {
            format!("{} chars, {} data bytes, to {sent} of {}", message.chars().count(), data.len(), targets.len())
        });
        OK
    }
}

/// Input and output selections share their rules.
///
/// # Safety
/// If `context` is non-null, it must point to a readable NUL-terminated C string.
unsafe fn set_device(
    chat: usize,
    ty: u32,
    context: *const c_char,
    async_id: usize,
    input: bool,
) -> u32 {
    if ty > SELECTION_MANUAL {
        return E_BAD_ARG;
    }
    // SAFETY: Caller guarantees `context` is a readable C string if non-null.
    let context = unsafe { text(context) };
    if ty == SELECTION_MANUAL && context.is_empty() {
        return E_BAD_ARG;
    }
    let mut s = crate::playfab::lock_sdk(&STATE, "playfab.party.state");
    if s.forgotten(chat) {
        return E_BAD_HANDLE;
    }
    let active_local = s
        .chat_order
        .iter()
        .copied()
        .find(|h| !s.forgotten(*h) && s.chats.get(h).is_some_and(|c| c.peer.is_none()));
    let is_active = active_local.is_none() || active_local == Some(chat);
    let c = try_party!(local_mut(&mut s, chat));
    // The device the selection names, if Windows has it. Looking opens nothing; the
    // microphone only opens once audio flows.
    let choice = match ty {
        SELECTION_SYSTEM_DEFAULT => voice::Choice::System,
        SELECTION_MANUAL => voice::Choice::Device(context.clone()),
        _ => voice::Choice::Communications,
    };
    let found = if ty == SELECTION_NONE || !voice::devices_allowed() {
        None
    } else {
        voice::snapshot()
            .side(!input)
            .resolve(&choice)
            .map(|e| e.id.clone())
    };
    let state = match (ty, &found) {
        (SELECTION_NONE, _) => DEVICE_NONE,
        (_, Some(_)) => DEVICE_INITIALIZED,
        (_, None) => DEVICE_NOT_FOUND,
    };
    let prev = if input { &c.input } else { &c.output };
    let changed = prev.ty != ty
        || prev.state != state
        || prev.device_id.to_bytes() != found.as_deref().unwrap_or("").as_bytes();
    if is_active && changed && (found.is_some() || ty == SELECTION_NONE) {
        voice::choose_device(!input, choice);
    }
    let new = Selection {
        ty,
        context: cstring(&context),
        device_id: cstring(found.as_deref().unwrap_or("")),
        state,
    };
    let old = std::mem::replace(if input { &mut c.input } else { &mut c.output }, new);
    const MAX_RETIRED: usize = 64;
    c.retired.push_back(old.context);
    c.retired.push_back(old.device_id);
    while c.retired.len() > MAX_RETIRED {
        c.retired.pop_front();
    }
    log!(
        "party-lan chat audio {} selection {ty} -> state {state} (devices allowed={})",
        if input { "input" } else { "output" },
        voice::devices_allowed()
    );
    s.push(DeviceChanged {
        ty: if input {
            LOCAL_CHAT_AUDIO_INPUT_CHANGED
        } else {
            LOCAL_CHAT_AUDIO_OUTPUT_CHANGED
        },
        chat,
        state,
        detail: 0,
    });
    s.push_with(
        SetDeviceCompleted {
            ty: if input {
                SET_CHAT_AUDIO_INPUT_COMPLETED
            } else {
                SET_CHAT_AUDIO_OUTPUT_COMPLETED
            },
            result: SUCCEEDED,
            detail: 0,
            chat,
            selection: ty,
            context: 0,
            async_id,
        },
        Vec::new(),
        Vec::new(),
        Some(cstring(&context)),
        |c, _, _, t| c.context = t,
    );
    s.apply_all();
    OK
}

/// # Safety
/// Non-null output pointers (`ty`, `context`, `device_id`) must be valid for writes.
unsafe fn get_selection(
    chat: usize,
    ty: *mut u32,
    context: *mut usize,
    device_id: *mut usize,
    input: bool,
) -> u32 {
    let mut s = crate::playfab::lock_sdk(&STATE, "playfab.party.state");
    let c = try_party!(local_mut(&mut s, chat));
    let sel = if input { &c.input } else { &c.output };
    // SAFETY: Caller guarantees non-null output pointers are valid for writes.
    unsafe {
        put(ty, sel.ty);
        put(context, sel.context.as_ptr() as usize);
        put(device_id, sel.device_id.as_ptr() as usize);
    }
    OK
}

crate::playfab::pf_getter! {
    /// # Safety
    /// If `context` is non-null, it must point to a readable NUL-terminated C string.
    pub(super) set_audio_input(chat: usize, ty: u32, context: *const c_char, async_id: usize) -> u32 =>
        // SAFETY: Caller guarantees `context` satisfies `set_device`'s contract.
        unsafe { set_device(chat, ty, context, async_id, true) };
    /// # Safety
    /// If `context` is non-null, it must point to a readable NUL-terminated C string.
    pub(super) set_audio_output(chat: usize, ty: u32, context: *const c_char, async_id: usize) -> u32 =>
        // SAFETY: Caller guarantees `context` satisfies `set_device`'s contract.
        unsafe { set_device(chat, ty, context, async_id, false) };
    /// # Safety
    /// Non-null output pointers must be valid for writes.
    pub(super) get_audio_input(chat: usize, ty: *mut u32, context: *mut usize, device_id: *mut usize) -> u32 =>
        // SAFETY: Caller guarantees non-null output pointers are valid for writes.
        unsafe { get_selection(chat, ty, context, device_id, true) };
    /// # Safety
    /// Non-null output pointers must be valid for writes.
    pub(super) get_audio_output(chat: usize, ty: *mut u32, context: *mut usize, device_id: *mut usize) -> u32 =>
        // SAFETY: Caller guarantees non-null output pointers are valid for writes.
        unsafe { get_selection(chat, ty, context, device_id, false) };
    /// # Safety
    /// Non-null output pointers must be valid for writes.
    pub(super) get_tts_profiles(chat: usize, count: *mut u32, out: *mut usize) -> u32 => {
        let mut s = crate::playfab::lock_sdk(&STATE, "playfab.party.state");
        try_party!(local_mut(&mut s, chat));
        // SAFETY: Caller guarantees non-null output pointers are valid for writes.
        unsafe { put(count, 0); put(out, 0); }
        OK
    };
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `usize`.
    pub(super) get_tts_profile(chat: usize, _ty: u32, out: *mut usize) -> u32 =>
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { local_get(chat, out, |_| 0) };
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `usize`.
    pub(super) get_language(chat: usize, out: *mut usize) -> u32 =>
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { local_get(chat, out, |c| c.language.as_ptr() as usize) };
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `u32`.
    pub(super) get_transcription_options(chat: usize, out: *mut u32) -> u32 =>
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { local_get(chat, out, |c| c.transcription) };
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `u32`.
    pub(super) get_text_chat_options(chat: usize, out: *mut u32) -> u32 =>
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { local_get(chat, out, |c| c.text_options) };
    /// # Safety
    /// If `out` is non-null, it must be valid for writing an `f32`.
    pub(super) get_render_volume(chat: usize, target: usize, out: *mut f32) -> u32 =>
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { local_remote_get(chat, target, out, |c| c.volumes.get(&target).copied().unwrap_or(1.0)) };
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `u8`.
    pub(super) get_input_muted(chat: usize, out: *mut u8) -> u32 =>
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { local_get(chat, out, |c| u8::from(c.input_muted)) };
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `u8`.
    pub(super) get_incoming_audio_muted(chat: usize, target: usize, out: *mut u8) -> u32 =>
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { get_incoming_muted(chat, target, out, true) };
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `u8`.
    pub(super) get_incoming_text_muted(chat: usize, target: usize, out: *mut u8) -> u32 =>
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { get_incoming_muted(chat, target, out, false) };
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `u32`.
    pub(super) get_voice_audio_options(chat: usize, out: *mut u32) -> u32 =>
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { local_get(chat, out, |c| c.voice_options) };
}

crate::playfab::pf_getter! { safe;
    pub(super) populate_tts_profiles(chat: usize, async_id: usize) -> u32 => {
        let mut s = crate::playfab::lock_sdk(&STATE, "playfab.party.state");
        try_party!(local_mut(&mut s, chat));
        // No text-to-speech on the LAN: it completes with no profiles.
        s.push(ChatAsyncCompleted {
            ty: POPULATE_AVAILABLE_TEXT_TO_SPEECH_PROFILES_COMPLETED,
            result: SUCCEEDED,
            detail: 0,
            chat,
            async_id,
        });
        OK
    };
    pub(super) set_input_muted(chat: usize, muted: u8) -> u32 => {
        let mut s = crate::playfab::lock_sdk(&STATE, "playfab.party.state");
        try_party!(local_mut(&mut s, chat)).input_muted = muted != 0;
        s.apply_all();
        OK
    };
    pub(super) set_incoming_audio_muted(chat: usize, target: usize, muted: u8) -> u32 =>
        set_incoming_muted(chat, target, muted, true);
    pub(super) set_incoming_text_muted(chat: usize, target: usize, muted: u8) -> u32 =>
        set_incoming_muted(chat, target, muted, false);
    pub(super) set_voice_audio_options(chat: usize, options: u32) -> u32 => {
        let mut s = crate::playfab::lock_sdk(&STATE, "playfab.party.state");
        // Noise suppression is kept as a setting; the LAN's level gate is all there is.
        try_party!(local_mut(&mut s, chat)).voice_options = options;
        OK
    };
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `language` is non-null, it must point to a readable NUL-terminated C string.
    pub(super) unsafe extern "system" fn set_language(chat: usize, language: *const c_char, async_id: usize) -> u32 {
        // SAFETY: Caller guarantees `language` is a readable C string if non-null.
        let language = unsafe { text(language) };
        if language.len() > MAX_LANGUAGE {
            return E_BAD_ARG;
        }
        let language = if language.is_empty() { default_language() } else { language };
        let mut s = crate::playfab::lock_sdk(&STATE, "playfab.party.state");
        if s.forgotten(chat) {
            return E_BAD_HANDLE;
        }
        let c = try_party!(local_mut(&mut s, chat));
        let old = std::mem::replace(&mut c.language, cstring(&language));
        const MAX_RETIRED: usize = 64;
        c.retired.push_back(old);
        if c.retired.len() > MAX_RETIRED {
            c.retired.pop_front();
        }
        let networks = c.networks.clone();
        s.push_with(
            SetLanguageCompleted {
                ty: SET_LANGUAGE_COMPLETED,
                result: SUCCEEDED,
                detail: 0,
                chat,
                language: 0,
                async_id,
            },
            Vec::new(),
            Vec::new(),
            Some(cstring(&language)),
            |c, _, _, t| c.language = t,
        );
        if let Some(lan) = net::lan() {
            for net in networks {
                s.advertise(lan, net);
            }
        }
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) extern "system" fn set_transcription_options(chat: usize, options: u32, async_id: usize) -> u32 {
        let mut s = crate::playfab::lock_sdk(&STATE, "playfab.party.state");
        let c = try_party!(local_mut(&mut s, chat));
        if options & TRANSCRIBE != 0 {
            super::super::note("PartyChatControlSetTranscriptionOptions with transcription on");
            return E_UNSUPPORTED;
        }
        c.transcription = options;
        s.push(SetOptionsCompleted {
            ty: SET_TRANSCRIPTION_OPTIONS_COMPLETED,
            result: SUCCEEDED,
            detail: 0,
            chat,
            options,
            async_id,
        });
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) extern "system" fn set_text_chat_options(chat: usize, options: u32, async_id: usize) -> u32 {
        let mut s = crate::playfab::lock_sdk(&STATE, "playfab.party.state");
        // Kept, but text arrives as sent (no translation or filtering on the LAN).
        try_party!(local_mut(&mut s, chat)).text_options = options;
        s.push(SetOptionsCompleted {
            ty: SET_TEXT_CHAT_OPTIONS_COMPLETED,
            result: SUCCEEDED,
            detail: 0,
            chat,
            options,
            async_id,
        });
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) extern "system" fn set_render_volume(chat: usize, target: usize, volume: f32) -> u32 {
        if !(0.0..=1.0).contains(&volume) {
            return E_BAD_ARG;
        }
        let mut s = crate::playfab::lock_sdk(&STATE, "playfab.party.state");
        if s.forgotten(chat) || s.forgotten(target) {
            return E_BAD_HANDLE;
        }
        try_party!(check_remote(&s, target));
        try_party!(local_mut(&mut s, chat)).volumes.insert(target, volume);
        s.apply_all();
        OK
    }
}

fn set_incoming_muted(chat: usize, target: usize, muted: u8, audio: bool) -> u32 {
    let mut s = crate::playfab::lock_sdk(&STATE, "playfab.party.state");
    if s.forgotten(chat) || s.forgotten(target) {
        return E_BAD_HANDLE;
    }
    try_party!(check_remote(&s, target));
    let c = try_party!(local_mut(&mut s, chat));
    let set = if audio {
        &mut c.audio_muted
    } else {
        &mut c.text_muted
    };
    if muted != 0 {
        set.insert(target);
    } else {
        set.remove(&target);
    }
    s.apply_all();
    OK
}

/// # Safety
/// If `out` is non-null, it must be valid for writing a `u8`.
unsafe fn get_incoming_muted(chat: usize, target: usize, out: *mut u8, audio: bool) -> u32 {
    let mut s = crate::playfab::lock_sdk(&STATE, "playfab.party.state");
    try_party!(check_remote(&s, target));
    let c = try_party!(local_mut(&mut s, chat));
    let set = if audio { &c.audio_muted } else { &c.text_muted };
    // SAFETY: Caller guarantees `out` is valid for writes if non-null.
    unsafe { put(out, u8::from(set.contains(&target))) };
    OK
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `u32`.
    pub(super) unsafe extern "system" fn get_local_chat_indicator(chat: usize, out: *mut u32) -> u32 {
        let s = crate::playfab::lock_sdk(&STATE, "playfab.party.state");
        let c = try_party!(local_ref(&s, chat));
        let talking = c
            .networks
            .iter()
            .filter_map(|n| s.networks.get(n))
            .any(|n| voice::talking(&room_of(&n.guid)));
        let has_input = c.capture.is_some() || c.input.state == DEVICE_INITIALIZED;
        let v = if !has_input {
            LOCAL_NO_INPUT
        } else if c.input_muted {
            LOCAL_INPUT_MUTED
        } else if talking {
            LOCAL_TALKING
        } else {
            LOCAL_SILENT
        };
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { put(out, v) };
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `u32`.
    pub(super) unsafe extern "system" fn get_chat_indicator(chat: usize, target: usize, out: *mut u32) -> u32 {
        let s = crate::playfab::lock_sdk(&STATE, "playfab.party.state");
        let talking = try_party!(remote_ref(&s, target)).talking;
        let c = try_party!(local_ref(&s, chat));
        let v = if c.audio_muted.contains(&target) {
            REMOTE_MUTED
        } else if c.permissions.get(&target).copied().unwrap_or(0) & RECEIVE_MICROPHONE_AUDIO == 0 {
            REMOTE_VOICE_DISABLED
        } else if talking {
            REMOTE_TALKING
        } else {
            REMOTE_SILENT
        };
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { put(out, v) };
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) extern "system" fn set_bitrate(chat: usize, bitrate: u32, async_id: usize) -> u32 {
        let mut s = crate::playfab::lock_sdk(&STATE, "playfab.party.state");
        // Kept for the game; LAN voice is uncompressed PCM.
        try_party!(local_mut(&mut s, chat)).bitrate = bitrate;
        s.push(SetBitrateCompleted {
            ty: SET_CHAT_AUDIO_ENCODER_BITRATE_COMPLETED,
            result: SUCCEEDED,
            detail: 0,
            chat,
            bitrate,
            async_id,
        });
        OK
    }
}

/// A getter that works for local and remote chat controls alike.
///
/// # Safety
/// If `out` is non-null, it must be valid for writing a `T`.
unsafe fn chat_get<T>(chat: usize, out: *mut T, f: impl FnOnce(&Chat) -> T) -> u32 {
    let s = crate::playfab::lock_sdk(&STATE, "playfab.party.state");
    let Some(c) = s.chats.get(&chat) else {
        return E_BAD_HANDLE;
    };
    // SAFETY: Caller guarantees `out` is valid for writes if non-null.
    unsafe { put(out, f(c)) };
    OK
}

crate::playfab::pf_getter! {
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `u32`.
    pub(super) get_bitrate(chat: usize, out: *mut u32) -> u32 =>
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { local_get(chat, out, |c| c.bitrate) };
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `u8`.
    pub(super) is_local(chat: usize, out: *mut u8) -> u32 =>
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { chat_get(chat, out, |c| u8::from(c.peer.is_none())) };
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `usize`.
    pub(super) get_device(chat: usize, out: *mut usize) -> u32 =>
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { chat_get(chat, out, |c| c.device) };
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `usize`.
    pub(super) get_entity_id(chat: usize, out: *mut usize) -> u32 =>
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { chat_get(chat, out, |c| c.entity.as_ptr() as usize) };
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `usize`.
    pub(super) get_entity_type(chat: usize, out: *mut usize) -> u32 =>
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { chat_get(chat, out, |c| c.entity_type.as_ptr() as usize) };
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `count` or `out` is non-null, it must be valid for writing.
    pub(super) unsafe extern "system" fn get_networks(chat: usize, count: *mut u32, out: *mut usize) -> u32 {
        let mut s = crate::playfab::lock_sdk(&STATE, "playfab.party.state");
        let Some(c) = s.chats.get(&chat) else {
            return E_BAD_HANDLE;
        };
        let nets = c.networks.clone();
        // SAFETY: Caller guarantees `count` and `out` are valid for writes if non-null.
        unsafe { give_list(&mut s, nets, count, out) }
    }
}
