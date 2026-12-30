use super::streams::{sink_submit_buffer, source_next_buffer};
use super::*;

#[test]
fn chat_layouts_match_party_h() {
    let p = std::mem::size_of::<usize>();
    let o = |x: usize| x.next_multiple_of(p);
    assert_eq!(std::mem::size_of::<AudioFormat>(), 20);
    assert_eq!(std::mem::size_of::<StreamConfig>(), 2 * p);
    assert_eq!(std::mem::offset_of!(CreateChatCompleted, device), o(12));
    assert_eq!(
        std::mem::offset_of!(CreateChatCompleted, chat),
        o(12) + 4 * p
    );
    assert_eq!(std::mem::offset_of!(ChatDestroyed, reason), p * 2);
    assert_eq!(
        std::mem::offset_of!(SetBitrateCompleted, async_id),
        o(o(12) + p + 4)
    );
    if p == 8 {
        // x64, as the PlayFab Party DLLs games ship are.
        assert_eq!(std::mem::offset_of!(TextReceived, receiver_count), 16);
        assert_eq!(std::mem::offset_of!(TextReceived, receivers), 24);
        assert_eq!(std::mem::offset_of!(TextReceived, text), 40);
        assert_eq!(std::mem::offset_of!(TextReceived, data_size), 48);
        assert_eq!(std::mem::offset_of!(TextReceived, data), 56);
        assert_eq!(std::mem::offset_of!(TextReceived, translations), 72);
        assert_eq!(std::mem::offset_of!(TextReceived, original_text), 88);
        assert_eq!(std::mem::offset_of!(TextReceived, detail), 96);
        assert_eq!(std::mem::size_of::<TextReceived>(), 104);
        assert_eq!(std::mem::offset_of!(SetDeviceCompleted, context), 32);
        assert_eq!(std::mem::offset_of!(DeviceChanged, state), 16);
        assert_eq!(std::mem::offset_of!(ChatLeftNetwork, network), 16);
        assert_eq!(std::mem::offset_of!(ChatLeftNetwork, chat), 24);
        assert_eq!(std::mem::offset_of!(ConnectChatCompleted, async_id), 32);
        assert_eq!(std::mem::offset_of!(ConfigureStreamCompleted, config), 24);
        assert_eq!(std::mem::offset_of!(SetOptionsCompleted, async_id), 32);
    }
}

#[test]
fn chat_text_round_trips() {
    let m = encode_text("hello, LAN \u{2713}", &[1, 2, 3]);
    assert_eq!(
        decode_text(&m),
        Some(("hello, LAN \u{2713}".to_string(), vec![1, 2, 3]))
    );
    assert_eq!(
        decode_text(&encode_text("", &[])),
        Some((String::new(), Vec::new()))
    );
    assert_eq!(decode_text(&[TEXT_MESSAGE, 9, 0, 0, 0, b'x']), None);
    assert_eq!(decode_text(&[7]), None);
}

#[test]
fn game_audio_becomes_pcm() {
    // Party's capture format: 24 kHz mono float.
    let f = voice_format(true);
    let bytes: Vec<u8> = [0.5f32, -1.0, 0.0]
        .iter()
        .flat_map(|x| x.to_le_bytes())
        .collect();
    let fr = to_frame(&f, &bytes);
    assert_eq!((fr.rate, fr.channels), (24_000, 1));
    assert_eq!(fr.samples, vec![16383, -32767, 0]);
    // Planar stereo 16-bit becomes interleaved.
    let planar = AudioFormat {
        samples_per_second: 48_000,
        channel_mask: 0,
        channel_count: 2,
        bits_per_sample: 16,
        sample_type: SAMPLE_INTEGER,
        interleaved: 0,
    };
    let bytes: Vec<u8> = [1i16, 2, 3, -1, -2, -3]
        .iter()
        .flat_map(|x| x.to_le_bytes())
        .collect();
    assert_eq!(to_frame(&planar, &bytes).samples, vec![1, -1, 2, -2, 3, -3]);
    assert!(format_supported(&planar));
    assert!(!format_supported(&AudioFormat {
        bits_per_sample: 8,
        ..planar
    }));
}

#[test]
fn voice_streams_cut_40ms_buffers() {
    let mut st = Stream::new(1, StreamKind::Voice, voice_format(false), 120);
    assert_eq!(st.max_buffers, 3);
    st.feed(&[7; 900]);
    assert!(st.queue.is_empty());
    st.feed(&[7; 100]);
    assert_eq!(st.queue.len(), 1);
    assert_eq!(st.partial.len(), 40);
    st.feed(&[7; 960 * 4]);
    assert_eq!(st.queue.len(), 3);
    assert_eq!(st.dropped, 2);
    assert_eq!(st.config.format, &*st.format as *const AudioFormat as usize);
}

#[test]
fn the_default_language_is_bcp47() {
    let l = default_language();
    assert!(
        !l.is_empty() && l.len() <= MAX_LANGUAGE && !l.contains('\0'),
        "{l}"
    );
}

#[test]
fn stream_bounds_and_bad_sink_buffers_are_rejected() {
    let st = Stream::new(1, StreamKind::Voice, voice_format(false), u32::MAX);
    assert_eq!(st.max_buffers, MAX_STREAM_BUFFERS as usize);
    // SAFETY: Each call either passes null or fails bounds checks before dereferencing.
    unsafe {
        assert_eq!(sink_submit_buffer(0, std::ptr::null()), E_BAD_ARG);
        let null_data = DataBuffer { buffer: 0, len: 16 };
        assert_eq!(sink_submit_buffer(0, &null_data), E_BAD_ARG);
        let huge = DataBuffer {
            buffer: std::ptr::NonNull::<u8>::dangling().as_ptr() as usize,
            len: MAX_SINK_BUFFER_BYTES + 1,
        };
        assert_eq!(sink_submit_buffer(0, &huge), E_BAD_ARG);
        assert_eq!(source_next_buffer(0, std::ptr::null_mut()), E_BAD_ARG);
    }

    // A null out-pointer must not pop a queued buffer into `lent`.
    let handle = 0xDEAD_BEEF_usize;
    {
        let mut st = Stream::new(1, StreamKind::Voice, voice_format(false), 120);
        st.feed(&[7; 960]);
        assert_eq!(st.queue.len(), 1);
        crate::playfab::common::lock_sdk(&STATE, "playfab.party.state")
            .streams
            .insert(handle, st);
    }
    // SAFETY: Null output pointer is rejected with `E_BAD_ARG` before mutating state.
    let rc = unsafe { source_next_buffer(handle, std::ptr::null_mut()) };
    let removed = crate::playfab::common::lock_sdk(&STATE, "playfab.party.state")
        .streams
        .remove(&handle)
        .expect("test stream present");
    assert_eq!(rc, E_BAD_ARG);
    assert_eq!(removed.queue.len(), 1);
    assert!(removed.lent.is_empty());
}

#[test]
fn voice_stream_feed_preserves_multi_frame_order_and_remainder() {
    let mut st = Stream::new(1, StreamKind::Voice, voice_format(false), 200);
    let mut input = Vec::with_capacity(BUFFER_SAMPLES * 2 + 123);
    input.extend((0..BUFFER_SAMPLES).map(|_| 11i16));
    input.extend((0..BUFFER_SAMPLES).map(|_| 22i16));
    input.extend((0..123).map(|_| 33i16));
    st.feed(&input);
    assert_eq!(st.queue.len(), 2);
    assert!(
        st.queue
            .front()
            .is_some_and(|b| b.len() == BUFFER_SAMPLES && b.iter().all(|&x| x == 11))
    );
    assert!(
        st.queue
            .back()
            .is_some_and(|b| b.len() == BUFFER_SAMPLES && b.iter().all(|&x| x == 22))
    );
    assert_eq!(st.partial.len(), 123);
    assert!(st.partial.iter().all(|&x| x == 33));
    st.feed(&vec![44i16; BUFFER_SAMPLES - 123]);
    assert_eq!(st.queue.len(), 3);
    assert!(st.partial.is_empty());
}

#[test]
fn intern_cstr_keeps_pointers_valid_and_deduplicates() {
    let mut pool = HashSet::new();
    let first = intern_cstr(&mut pool, "dev-0");
    let first_ptr = first.as_ptr();
    // Simulate > 32 device changes (> 64 distinct strings) without evicting earlier buffers.
    for i in 1..100 {
        let _ = intern_cstr(&mut pool, &format!("dev-{i}"));
    }
    let again = intern_cstr(&mut pool, "dev-0");
    assert_eq!(again.as_ptr(), first_ptr);
    assert_eq!(pool.len(), 100);
    assert_eq!(
        // SAFETY: `first_ptr` stays valid for the lifetime of `pool`.
        unsafe { std::ffi::CStr::from_ptr(first_ptr) }.to_bytes(),
        b"dev-0"
    );
}
