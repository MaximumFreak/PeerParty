use super::*;

// ---- audio manipulation streams ----

fn slot(c: &mut Chat, kind: StreamKind) -> &mut Option<usize> {
    match kind {
        StreamKind::Voice => &mut c.voice,
        StreamKind::Capture => &mut c.capture,
        StreamKind::Render => &mut c.render,
    }
}

/// Makes, replaces or (null configuration) removes a chat control's stream.
///
/// # Safety
/// If `config` is non-null, it must be valid for reading a `StreamConfig`, and if its
/// `format` field is non-zero it must point to a readable `AudioFormat`.
unsafe fn configure_stream(
    chat: usize,
    config: *const StreamConfig,
    async_id: usize,
    kind: StreamKind,
) -> u32 {
    let requested = if config.is_null() {
        None
    } else {
        // SAFETY: Checked non-null; caller guarantees `config` is valid for reads.
        let c = unsafe { config.read_unaligned() };
        let format = (c.format != 0).then(|| {
            // SAFETY: Caller guarantees non-zero `c.format` points to a readable `AudioFormat`.
            unsafe { (c.format as *const AudioFormat).read_unaligned() }
        });
        Some((format, c.max_total_ms))
    };
    let mut guard = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
    let s = &mut *guard;
    if s.forgotten(chat) {
        return E_BAD_HANDLE;
    }
    let Some(c) = s.chats.get(&chat) else {
        return E_BAD_HANDLE;
    };
    let local = c.peer.is_none();
    match kind {
        // A local chat control's own voice stream (its processed microphone audio
        // handed to the game) isn't carried.
        StreamKind::Voice if local => {
            super::super::note(
                "PartyChatControlConfigureAudioManipulationVoiceStream for a local chat control",
            );
            return E_UNSUPPORTED;
        }
        StreamKind::Capture | StreamKind::Render if !local => return E_BAD_ARG,
        _ => {}
    }
    let format = match (kind, requested.as_ref().and_then(|r| r.0)) {
        (StreamKind::Voice, Some(f)) if f != voice_format(false) => return E_BAD_ARG,
        (StreamKind::Capture, Some(f)) if !format_supported(&f) || f.channel_count != 1 => {
            return E_BAD_ARG;
        }
        (StreamKind::Render, Some(f)) if !format_supported(&f) => return E_BAD_ARG,
        (_, Some(f)) => f,
        (StreamKind::Voice, None) => voice_format(false),
        (StreamKind::Capture, None) => voice_format(true),
        (StreamKind::Render, None) => AudioFormat {
            samples_per_second: 48_000,
            channel_mask: 0,
            channel_count: 2,
            bits_per_sample: 32,
            sample_type: SAMPLE_FLOAT,
            interleaved: 1,
        },
    };
    let new = requested.map(|(_, max_ms)| {
        let h = handle();
        s.streams
            .insert(h, Stream::new(chat, kind, format, max_ms.max(40)));
        h
    });
    let Some(c) = s.chats.get_mut(&chat) else {
        return E_BAD_HANDLE;
    };
    let old = std::mem::replace(slot(c, kind), new);
    // The old stream stays valid until the game has seen this batch.
    s.forget.extend(old);
    let config_ptr = new
        .and_then(|h| s.streams.get(&h))
        .map_or(0, |st| &*st.config as *const StreamConfig as usize);
    let ty = match kind {
        StreamKind::Voice => CONFIGURE_VOICE_STREAM_COMPLETED,
        StreamKind::Capture => CONFIGURE_CAPTURE_STREAM_COMPLETED,
        StreamKind::Render => CONFIGURE_RENDER_STREAM_COMPLETED,
    };
    s.push(ConfigureStreamCompleted {
        ty,
        result: SUCCEEDED,
        detail: 0,
        chat,
        config: config_ptr,
        async_id,
    });
    log!(
        "party-lan chat {kind:?} stream {} ({} Hz, {} ch, {}-bit)",
        if new.is_some() { "on" } else { "off" },
        format.samples_per_second,
        format.channel_count,
        format.bits_per_sample
    );
    s.apply_all();
    OK
}

/// # Safety
/// If `out` is non-null, it must be valid for writing a `usize`.
unsafe fn get_stream(chat: usize, out: *mut usize, kind: StreamKind) -> u32 {
    let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
    let Some(c) = s.chats.get_mut(&chat) else {
        return E_BAD_HANDLE;
    };
    let h = *slot(c, kind);
    // SAFETY: Caller guarantees `out` is valid for writes if non-null.
    unsafe { put(out, h.unwrap_or(0)) };
    if h.is_some() { OK } else { E_BAD_ARG }
}

/// # Safety
/// If `out` is non-null, it must be valid for writing a `T`.
unsafe fn stream_get<T>(
    stream: usize,
    out: *mut T,
    voice_only: bool,
    f: impl FnOnce(&Stream) -> T,
) -> u32 {
    let s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
    let Some(st) = s
        .streams
        .get(&stream)
        .filter(|st| !voice_only || st.kind == StreamKind::Voice)
    else {
        return E_BAD_HANDLE;
    };
    // SAFETY: Caller guarantees `out` is valid for writes if non-null.
    unsafe { put(out, f(st)) };
    OK
}

crate::playfab::common::pf_getter! {
    /// # Safety
    /// If `config` is non-null, it must satisfy `configure_stream`'s contract.
    pub(super) configure_voice_stream(chat: usize, config: *const StreamConfig, async_id: usize) -> u32 =>
        // SAFETY: Caller guarantees `config` satisfies `configure_stream`'s contract.
        unsafe { configure_stream(chat, config, async_id, StreamKind::Voice) };
    /// # Safety
    /// If `config` is non-null, it must satisfy `configure_stream`'s contract.
    pub(super) configure_capture_stream(chat: usize, config: *const StreamConfig, async_id: usize) -> u32 =>
        // SAFETY: Caller guarantees `config` satisfies `configure_stream`'s contract.
        unsafe { configure_stream(chat, config, async_id, StreamKind::Capture) };
    /// # Safety
    /// If `config` is non-null, it must satisfy `configure_stream`'s contract.
    pub(super) configure_render_stream(chat: usize, config: *const StreamConfig, async_id: usize) -> u32 =>
        // SAFETY: Caller guarantees `config` satisfies `configure_stream`'s contract.
        unsafe { configure_stream(chat, config, async_id, StreamKind::Render) };
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `usize`.
    pub(super) get_voice_stream(chat: usize, out: *mut usize) -> u32 =>
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { get_stream(chat, out, StreamKind::Voice) };
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `usize`.
    pub(super) get_capture_stream(chat: usize, out: *mut usize) -> u32 =>
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { get_stream(chat, out, StreamKind::Capture) };
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `usize`.
    pub(super) get_render_stream(chat: usize, out: *mut usize) -> u32 =>
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { get_stream(chat, out, StreamKind::Render) };
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `StreamConfig`.
    pub(super) stream_get_configuration(stream: usize, out: *mut StreamConfig) -> u32 =>
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { stream_get(stream, out, false, |st| StreamConfig { format: st.config.format, max_total_ms: st.config.max_total_ms }) };
    /// # Safety
    /// If `out` is non-null, it must be valid for writing an `AudioFormat`.
    pub(super) stream_get_format(stream: usize, out: *mut AudioFormat) -> u32 =>
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { stream_get(stream, out, false, |st| *st.format) };
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `u32`.
    pub(super) source_buffer_count(stream: usize, out: *mut u32) -> u32 =>
        // SAFETY: Caller guarantees `out` is valid for writes if non-null.
        unsafe { stream_get(stream, out, true, |st| st.queue.len() as u32) };
}

crate::playfab::common::pf_getter! { safe;
    pub(super) source_return_buffer(stream: usize, buffer: usize) -> u32 => {
        let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        let Some(st) = s.streams.get_mut(&stream).filter(|st| st.kind == StreamKind::Voice) else {
            return E_BAD_HANDLE;
        };
        if st.lent.remove(&buffer).is_some() { OK } else { E_BAD_ARG }
    };
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `out` is non-null, it must be valid for writing a `DataBuffer`.
    pub(super) unsafe extern "system" fn source_next_buffer(stream: usize, out: *mut DataBuffer) -> u32 {
        if out.is_null() {
            return E_BAD_ARG;
        }
        let mut s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        let Some(st) = s.streams.get_mut(&stream).filter(|st| st.kind == StreamKind::Voice) else {
            return E_BAD_HANDLE;
        };
        let Some(buf) = st.queue.pop_front() else {
            // SAFETY: Checked non-null; caller guarantees `out` is valid for writes.
            unsafe { put(out, DataBuffer { buffer: 0, len: 0 }) };
            return E_NO_BUFFER;
        };
        let ptr = buf.as_ptr() as usize;
        let len = (buf.len() * 2) as u32;
        st.lent.insert(ptr, buf);
        // SAFETY: Checked non-null; caller guarantees `out` is valid for writes.
        unsafe { put(out, DataBuffer { buffer: ptr, len }) };
        OK
    }
}

crate::sys::ffi::ffi_fn! {
    /// # Safety
    /// If `buffer` is non-null, it must be valid for reading a `DataBuffer` whose
    /// non-empty `buffer` slice is readable for `len` bytes.
    pub(super) unsafe extern "system" fn sink_submit_buffer(stream: usize, buffer: *const DataBuffer) -> u32 {
        if buffer.is_null() {
            return E_BAD_ARG;
        }
        // SAFETY: Checked non-null; caller guarantees `buffer` is valid for reads.
        let b = unsafe { buffer.read_unaligned() };
        if b.len > MAX_SINK_BUFFER_BYTES || (b.len > 0 && b.buffer == 0) {
            return E_BAD_ARG;
        }
        let s = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state");
        let Some(st) = s.streams.get(&stream) else {
            return E_BAD_HANDLE;
        };
        // SAFETY: Caller guarantees the buffer slice is readable for `b.len` bytes.
        let Some(bytes) = (unsafe {
            crate::sys::ffi::bounded_bytes(
                b.buffer as *const u8,
                b.len as usize,
                MAX_SINK_BUFFER_BYTES as usize,
            )
        }) else {
            return E_BAD_ARG;
        };
        let (kind, chat) = (st.kind, st.chat);
        let frame = to_frame(&st.format, bytes);
        let Some(c) = s.chats.get(&chat) else {
            return E_BAD_HANDLE;
        };
        if frame.samples.is_empty() {
            return OK;
        }
        let (input_muted, output_state) = (c.input_muted, c.output.state);
        let rooms: Vec<String> = if kind == StreamKind::Capture && !input_muted {
            c.networks
                .iter()
                .filter_map(|n| s.networks.get(n))
                .map(|n| room_of(&n.guid))
                .collect()
        } else {
            Vec::new()
        };
        drop(s);
        match kind {
            StreamKind::Capture => {
                // Treated as microphone audio: sent to the rooms of the networks it's in,
                // under the same permissions and mute.
                if input_muted {
                    return OK;
                }
                let Some(lan) = net::lan() else { return OK };
                for room in rooms {
                    voice::send_audio(lan, &room, &frame);
                }
                trace("capture stream", || format!("{} samples at {} Hz", frame.samples.len(), frame.rate));
            }
            StreamKind::Render => {
                if output_state == DEVICE_INITIALIZED {
                    voice::play_local(&frame, 1.0);
                }
            }
            StreamKind::Voice => return E_BAD_HANDLE,
        }
        OK
    }
}
