use super::opus::{OPUS_RATES, encode_audio, opus_bitrate, opus_length, opus_takes};
use super::*;

/// A voice frame of a shape Opus takes goes as Opus and comes back as audio of the
/// same format, much smaller; another shape goes as raw PCM.
#[test]
fn voice_goes_as_opus() {
    let (mut a, mut b) = (Opus::default(), Opus::default());
    let speaker = PeerId([1; 16]);
    for (rate, channels, n) in [
        (16_000, 1, 320),
        (48_000, 2, 960),
        (48_000, 1, 480),
        (24_000, 1, 1440),
        (8_000, 1, 160),
    ] {
        let mut total = 0;
        let mut energy = 0f64;
        for k in 0..25 {
            let samples: Vec<i16> = (0..n * channels as usize)
                .map(|i| {
                    ((((k * n) + i / channels as usize) as f64 * 1300.0 / rate as f64).sin()
                        * 9000.0) as i16
                })
                .collect();
            let f = Frame {
                rate,
                channels,
                samples,
            };
            let msg = a.encode(&f).expect("Opus takes it");
            total += msg.len();
            let back = b.decode(speaker, &msg).expect("decodes");
            assert_eq!(
                (back.rate, back.channels, back.samples.len()),
                (rate, channels, f.samples.len())
            );
            if k > 5 {
                energy += back
                    .samples
                    .iter()
                    .map(|s| (*s as f64).powi(2))
                    .sum::<f64>();
            }
        }
        let raw = 25 * (6 + n * channels as usize * 2);
        assert!(
            total * 4 < raw,
            "{rate} Hz x{channels}: {total} bytes, raw {raw}"
        );
        assert!(energy > 0.0, "{rate} Hz x{channels}: silence came back");
    }
    // Not Opus's: an odd rate, an odd length, three channels.
    for f in [
        Frame {
            rate: 44_100,
            channels: 1,
            samples: vec![0; 441],
        },
        Frame {
            rate: 16_000,
            channels: 1,
            samples: vec![0; 300],
        },
        Frame {
            rate: 48_000,
            channels: 3,
            samples: vec![0; 1440],
        },
    ] {
        assert!(a.encode(&f).is_none(), "{f:?}");
    }
}

/// What a speaker's Opus messages may claim: a bad header or packet is dropped, and
/// junk never takes the decoder down.
#[test]
fn bad_opus_messages_are_dropped() {
    let mut o = Opus::default();
    let p = PeerId([1; 16]);
    let head = |rate: u32, ch: u8, n: u16| {
        let mut b = vec![OPUS];
        b.extend_from_slice(&rate.to_le_bytes());
        b.push(ch);
        b.extend_from_slice(&n.to_le_bytes());
        b
    };
    for b in [
        head(44_100, 1, 441),
        head(16_000, 3, 320),
        head(16_000, 1, 321),
        head(16_000, 0, 320),
        vec![OPUS, 1, 2],
    ] {
        assert!(o.decode(p, &b).is_none());
    }
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    for _ in 0..3000 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let mut b = head(16_000, 1, 320);
        b.extend((0..(x % 200) as usize).map(|i| (x >> (i % 56)) as u8));
        let _ = o.decode(p, &b);
    }
    assert!(o.dec.len() <= 1);
    o.forget(&p);
    assert!(o.dec.is_empty(), "a speaker who left keeps no decoder");
}

#[test]
fn audio_frames_round_trip() {
    let f = Frame {
        rate: 48_000,
        channels: 2,
        samples: vec![1, -2, 300, -32768, 32767, 0],
    };
    assert_eq!(decode_audio(&encode_audio(&f)), Some(f));
    assert_eq!(decode_audio(&[AUDIO, 0, 0, 0, 0, 1]), None);
}

/// A frame says its own rate, and playing it means resampling to the device's: at a
/// rate of 1 each sample sent became 16,000 to compute, on the game's thread.
#[test]
fn frames_with_absurd_formats_are_dropped() {
    let frame = |rate: u32, channels: u8, samples: usize| {
        let mut b = vec![AUDIO];
        b.extend_from_slice(&rate.to_le_bytes());
        b.push(channels);
        b.resize(6 + samples * 2, 0);
        b
    };
    assert!(decode_audio(&frame(16_000, 1, 320)).is_some());
    assert!(decode_audio(&frame(48_000, 2, 1920)).is_some());
    for (rate, channels, samples) in [
        (1, 1, 4000),
        (7_999, 1, 320),
        (4_000_000_000, 1, 320),
        (16_000, 9, 320),
        (16_000, 0, 320),
        (16_000, 1, 16_001),
        (16_000, 1, 0),
        (48_000, 2, 3),
    ] {
        assert_eq!(
            decode_audio(&frame(rate, channels, samples)),
            None,
            "{rate} Hz, {channels} channels, {samples} samples"
        );
    }
    // Truncated sample (odd byte count).
    let mut odd = frame(16_000, 1, 1);
    odd.push(0);
    assert_eq!(decode_audio(&odd), None);
}

/// A public player isn't in a room for saying so, or for sending audio; they are
/// once the player here has invited them, and out again when that no longer holds.
#[test]
fn a_stranger_is_in_a_room_only_while_vouched_for() {
    use peerparty_core::inet::{self, public};
    use peerparty_core::{Identity, Lobby, Options, Permission, Trust};
    fn quiet(_: &str) {}
    let base = peerparty_core::test_ports::claim(4);
    let port = |n: u16| base + n;
    let start = |name: &str, mine: u16, theirs: u16, disc: u16| {
        let mut c = inet::Config::public(public::PublicCfg::ephemeral(name));
        c.port = mine;
        c.peers = vec![format!("127.0.0.1:{theirs}")];
        (c.dht, c.bootstrap, c.stun, c.node_cache, c.allow_private) =
            (false, Vec::new(), Vec::new(), None, true);
        Lan::start(Options {
            game: format!("test:voice-strangers:{}", std::process::id()),
            identity: Identity::ephemeral(name),
            discovery_port: disc,
            extra_targets: Vec::new(),
            log: quiet,
            internet: None,
            public: Some(c),
            lan_discovery: false,
            public_voice: None,
        })
        .unwrap()
    };
    // `me` is this copy, with voice.rs's rooms; `them` is a stranger driven by hand.
    let (me, them) = (
        start("me", port(0), port(1), port(2)),
        start("them", port(1), port(0), port(3)),
    );
    me.set_public_voice(true);
    them.set_public_voice(true);
    let room = format!("strangers-{}", std::process::id());
    let sock = socket(&room);
    // What `them` got on the room's socket, and one turn of both copies.
    let mut got: Vec<Vec<u8>> = Vec::new();
    let mut turn = |got: &mut Vec<Vec<u8>>| {
        for l in [&me, &them] {
            l.tick();
        }
        for e in me.poll() {
            on_event(&me, &e);
        }
        for e in them.poll() {
            if let Event::ChanRequest { peer, socket } = &e {
                them.accept(*peer, socket);
            }
        }
        pump(&me);
        while let Some(p) = them.receive_where(None, |s| s == sock) {
            got.push(p.data);
        }
    };
    let wait = |what: &str,
                got: &mut Vec<Vec<u8>>,
                turn: &mut dyn FnMut(&mut Vec<Vec<u8>>),
                done: &dyn Fn(&[Vec<u8>]) -> bool| {
        let until = Instant::now() + Duration::from_secs(30);
        while !done(got) {
            assert!(Instant::now() < until, "timed out waiting for {what}");
            turn(got);
            if !done(got) {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    };
    let wait_quiet =
        |dur: Duration, got: &mut Vec<Vec<u8>>, turn: &mut dyn FnMut(&mut Vec<Vec<u8>>)| {
            let until = Instant::now() + dur;
            while Instant::now() < until {
                turn(got);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
    wait("the two to meet", &mut got, &mut turn, &|_| {
        me.peer_trust(them.me()) == Some(Trust::Public) && them.peer_trust(me.me()).is_some()
    });

    join(&me, &room, false, false);
    // The stranger says it joined, says it's here, and sends audio and data.
    let audio = encode_audio(&Frame {
        rate: 16_000,
        channels: 1,
        samples: vec![9; 320],
    });
    for (ch, msg, reliable) in [
        (CH_CTRL, vec![JOIN], true),
        (CH_CTRL, vec![HERE], true),
        (CH_AUDIO, audio.clone(), false),
        (CH_DATA, vec![DATA, 1], true),
    ] {
        them.send(
            me.me(),
            &sock,
            ch,
            &msg,
            peerparty_core::SendOpts::reliable(reliable).with_allow_delayed(reliable),
        );
    }
    wait_quiet(Duration::from_millis(1500), &mut got, &mut turn);
    assert!(
        members(&room).is_empty(),
        "a stranger joined a room by saying so"
    );
    assert!(
        got.is_empty(),
        "a stranger was told of, or answered from, a room: {got:?}"
    );
    assert!(take(&room).is_empty());

    // The player here invites them (to a lobby of theirs): now they are told of the
    // room, and their answer makes them a member who is sent its audio.
    let mut l = Lobby::new("test.lobby");
    l.permission = Permission::InviteOnly;
    let lobby = me.create_lobby(l).unwrap();
    me.invite(Some(them.me()), "", Some(&lobby));
    wait("the room to be announced", &mut got, &mut turn, &|g| {
        g.iter().any(|m| m == &[JOIN])
    });
    them.send(
        me.me(),
        &sock,
        CH_CTRL,
        &[HERE],
        peerparty_core::SendOpts::RELIABLE,
    );
    wait("the stranger to be a member", &mut got, &mut turn, &|_| {
        members(&room) == [them.me()]
    });
    got.clear();
    send_audio(
        &me,
        &room,
        &Frame {
            rate: 16_000,
            channels: 1,
            samples: vec![3; 320],
        },
    );
    wait("our audio to reach them", &mut got, &mut turn, &|g| {
        g.iter().any(|m| m.first() == Some(&OPUS))
    });

    // Shown the door (which takes the invite back), they are out of the room too.
    them.join_by_id("test.lobby", &lobby.id).unwrap();
    wait("them to join the lobby", &mut got, &mut turn, &|_| {
        me.lobby(&lobby.id).is_some_and(|l| l.members.len() == 2)
    });
    me.kick(&lobby.id, them.me()).unwrap();
    wait("them to be out of the room", &mut got, &mut turn, &|_| {
        members(&room).is_empty()
    });
    got.clear();
    send_audio(
        &me,
        &room,
        &Frame {
            rate: 16_000,
            channels: 1,
            samples: vec![3; 320],
        },
    );
    them.send(
        me.me(),
        &sock,
        CH_AUDIO,
        &audio,
        peerparty_core::SendOpts::UNRELIABLE_NO_DELAY,
    );
    wait_quiet(Duration::from_millis(1000), &mut got, &mut turn);
    assert!(
        got.is_empty() && members(&room).is_empty(),
        "audio went to, or came from, someone no longer in the room"
    );
    leave(&me, &room);
    me.shutdown();
    them.shutdown();
}

/// Blocking a member stops our audio and data to them as well as theirs to us;
/// muting only stops theirs.
#[test]
fn blocking_works_both_ways() {
    let (a, b) = (PeerId([1; 16]), PeerId([2; 16]));
    let mut r = Room::new(false, false);
    r.members.extend([a, b]);
    assert_eq!(r.audio_to(), [a, b]);
    r.muted.insert(b);
    assert!(!r.hears(b) && r.hears(a));
    assert_eq!(r.audio_to(), [a, b], "muting stops only what we hear");
    r.muted.clear();
    r.blocked.insert(b);
    assert!(!r.hears(b) && r.hears(a));
    assert_eq!(r.audio_to(), [a]);
    assert_eq!(r.data_to(), [a]);
    r.blocked.remove(&b);
    assert_eq!(r.audio_to(), [a, b]);
    assert_eq!(r.data_to(), [a, b]);
    assert!(r.hears(b));
}

#[test]
fn frames_become_16k_mono() {
    // 10 ms of 48 kHz stereo is 160 samples at 16 kHz.
    let f = Frame {
        rate: 48_000,
        channels: 2,
        samples: vec![1000; 960],
    };
    let out = to_device(&f);
    assert_eq!(out.len(), 160);
    assert!(out.iter().all(|s| *s == 1000));
    let same = Frame {
        rate: 16_000,
        channels: 1,
        samples: vec![5, 6, 7],
    };
    assert_eq!(to_device(&same), vec![5, 6, 7]);
    // 40 ms of 16 kHz is 960 samples at 24 kHz (Party's voice format).
    let up = resample(
        &Frame {
            rate: 16_000,
            channels: 1,
            samples: vec![-700; 640],
        },
        24_000,
    );
    assert_eq!(up.len(), 960);
    assert!(up.iter().all(|s| *s == -700));
}

#[test]
fn panning_keeps_the_near_side_full_and_the_far_side_audible() {
    assert_eq!(pan_gains(0.0), [1.0, 1.0]);
    assert_eq!(pan_gains(1.0), [0.25, 1.0]);
    assert_eq!(pan_gains(-1.0), [1.0, 0.25]);
    assert_eq!(pan_gains(5.0), [0.25, 1.0]);
    assert_eq!(pan_gains(f32::NAN), [1.0, 1.0]);
    let [l, r] = pan_gains(0.5);
    assert!((l - 0.625).abs() < 1e-6 && r == 1.0);
}

#[test]
fn frames_play_in_stereo() {
    // Mono goes to both sides; stereo keeps its sides (48 kHz to 16 kHz).
    assert_eq!(
        to_stereo(&Frame {
            rate: 16_000,
            channels: 1,
            samples: vec![7, -7]
        }),
        vec![[7, 7], [-7, -7]]
    );
    let st = to_stereo(&Frame {
        rate: 48_000,
        channels: 2,
        samples: [100, -100].repeat(480),
    });
    assert_eq!(st.len(), 160);
    assert!(st.iter().all(|s| *s == [100, -100]));
}

/// The speakers open on the chosen device and move when the choice does; silence
/// plays (nothing to check on a PC with fewer than two speakers, or with
/// `PEERPARTY_VOICE=0`).
#[cfg(windows)]
#[test]
fn the_speakers_open_on_the_chosen_device_and_follow_the_choice() {
    let s = snapshot();
    if s.output.list.len() < 2 || !devices_allowed() {
        eprintln!("fewer than two speakers, or devices off: skipped");
        return;
    }
    let before = endpoints::chosen(true);
    let room = format!("speakers-test-{}", std::process::id());
    crate::sys::lock(&S)
        .rooms
        .insert(room.clone(), Room::new(false, true));
    devices::update();
    let open_on = |want: Option<Option<String>>| {
        let until = Instant::now() + Duration::from_secs(10);
        while *crate::sys::lock(&devices::SPEAKERS_OPEN) != want {
            assert!(Instant::now() < until, "speakers didn't come to {want:?}");
            play_local(
                &Frame {
                    rate: DEVICE_RATE,
                    channels: 2,
                    samples: vec![0; FRAME * 2],
                },
                1.0,
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    for e in s.output.list.iter().take(2) {
        choose_device(true, Choice::Device(e.id.clone()));
        open_on(Some(Some(e.id.clone())));
    }
    crate::sys::lock(&S).rooms.remove(&room);
    devices::update();
    open_on(None);
    choose_device(true, before);
}

/// Every endpoint Windows lists has its waveIn / waveOut number, so a chosen device
/// opens (nothing to check on a PC without sound devices).
#[cfg(windows)]
#[test]
fn endpoints_map_to_wave_devices() {
    let s = snapshot();
    for (output, side) in [(false, &s.input), (true, &s.output)] {
        for e in &side.list {
            assert!(
                devices::wave_index(output, &e.id).is_some(),
                "no wave device for {e:?}"
            );
        }
    }
}

#[test]
fn nan_volume_falls_back_to_unity_and_events_stay_bounded() {
    let room = format!("nan-vol-{}", std::process::id());
    crate::sys::lock(&S)
        .rooms
        .insert(room.clone(), Room::new(false, false));
    assert!(set_volume(&room, None, f32::NAN));
    assert!(set_volume(&room, Some(PeerId([1; 16])), f32::INFINITY));
    with_room(&room, |r| {
        assert_eq!(r.volume_out, 1.0);
        assert_eq!(r.peer_volume.get(&PeerId([1; 16])), Some(&1.0));
        for _ in 0..EVENTS_MAX + 50 {
            r.push_event(RoomEvent::Joined(PeerId([1; 16])));
        }
        assert_eq!(r.events.len(), EVENTS_MAX);
    });
    crate::sys::lock(&S).rooms.remove(&room);
}

#[test]
fn the_gate_holds_after_speech() {
    let mut g = Gate { hold: 0 };
    assert!(!g.open(&[0; 320]));
    assert!(g.open(&[3000; 320]));
    for _ in 0..15 {
        assert!(g.open(&[0; 320]));
    }
    assert!(!g.open(&[0; 320]));
}

#[test]
fn wave_in_fallback_reopens_to_retry_aec_on_speaker_switch() {
    let ep = |id: &str| Endpoint {
        id: id.into(),
        name: id.into(),
    };
    let initial = [Some(ep("mic-a")), Some(ep("spk-a"))];
    let speaker_changed = [Some(ep("mic-a")), Some(ep("spk-b"))];
    let mic_changed = [Some(ep("mic-b")), Some(ep("spk-a"))];
    let no_mic_a = [None, Some(ep("spk-a"))];
    let no_mic_b = [None, Some(ep("spk-b"))];

    // Unchanged pair stays on waveIn.
    assert!(!devices::should_reopen_wave_in(
        true,
        Some(&initial),
        &initial,
        &initial
    ));
    // Switching speakers while AEC is enabled breaks out to retry AEC.
    assert!(devices::should_reopen_wave_in(
        true,
        Some(&initial),
        &initial,
        &speaker_changed
    ));
    // Switching speakers when AEC is disabled does not interrupt waveIn.
    assert!(!devices::should_reopen_wave_in(
        false,
        None,
        &initial,
        &speaker_changed
    ));
    // Switching microphones always reopens waveIn.
    assert!(devices::should_reopen_wave_in(
        false,
        None,
        &initial,
        &mic_changed
    ));
    assert!(devices::should_reopen_wave_in(
        true,
        Some(&initial),
        &initial,
        &mic_changed
    ));
    // Without a mic endpoint, speaker changes don't reopen waveIn.
    assert!(!devices::should_reopen_wave_in(
        true, None, &no_mic_a, &no_mic_b
    ));
}

#[test]
fn opus_frame_length_and_bitrate_rules() {
    for rate in OPUS_RATES {
        let per_ms = rate as usize / 1000;
        for n in [
            per_ms * 5 / 2,
            per_ms * 5,
            per_ms * 10,
            per_ms * 20,
            per_ms * 40,
            per_ms * 60,
        ] {
            assert_eq!(opus_length(rate, n), Some(n));
            let mono = Frame {
                rate,
                channels: 1,
                samples: vec![0; n],
            };
            assert_eq!(opus_takes(&mono), Some(n));
            let stereo = Frame {
                rate,
                channels: 2,
                samples: vec![0; n * 2],
            };
            assert_eq!(opus_takes(&stereo), Some(n));
        }
        assert_eq!(opus_length(rate, 0), None);
        assert_eq!(opus_length(rate, per_ms * 15), None);
    }
    assert_eq!(opus_length(44_100, 441), None);
    assert_eq!(opus_length(0, 160), None);

    // Invalid channel counts or odd stereo sample counts are rejected.
    assert_eq!(
        opus_takes(&Frame {
            rate: 16_000,
            channels: 0,
            samples: vec![0; 320],
        }),
        None
    );
    assert_eq!(
        opus_takes(&Frame {
            rate: 16_000,
            channels: 3,
            samples: vec![0; 960],
        }),
        None
    );
    assert_eq!(
        opus_takes(&Frame {
            rate: 16_000,
            channels: 2,
            samples: vec![0; 639],
        }),
        None
    );

    assert_eq!(opus_bitrate(8_000, 1), 16_000);
    assert_eq!(opus_bitrate(16_000, 1), 24_000);
    assert_eq!(opus_bitrate(48_000, 1), 32_000);
    assert_eq!(opus_bitrate(48_000, 2), 48_000);
}

#[test]
fn decode_audio_validates_headers_alignment_and_bounds() {
    let f = Frame {
        rate: 16_000,
        channels: 2,
        samples: vec![100, -100, 32_000, -32_000],
    };
    let wire = encode_audio(&f);
    assert_eq!(decode_audio(&wire), Some(f));

    // Short buffer or wrong tag.
    assert_eq!(decode_audio(&[]), None);
    assert_eq!(decode_audio(&[AUDIO, 0, 0, 0, 0]), None);
    let mut wrong_tag = wire.clone();
    wrong_tag[0] = OPUS;
    assert_eq!(decode_audio(&wrong_tag), None);

    // Rate outside 8_000..=96_000.
    for bad_rate in [0u32, 1, 7_999, 96_001] {
        let mut b = wire.clone();
        b[1..5].copy_from_slice(&bad_rate.to_le_bytes());
        assert_eq!(decode_audio(&b), None);
    }

    // Invalid channel counts.
    for bad_ch in [0u8, 9, 255] {
        let mut b = wire.clone();
        b[5] = bad_ch;
        assert_eq!(decode_audio(&b), None);
    }

    // Empty payload and channel-misaligned payload.
    assert_eq!(decode_audio(&wire[..6]), None);
    assert_eq!(decode_audio(&wire[..8]), None);
    assert_eq!(decode_audio(&wire[..7]), None);

    // Over-1-second payload is rejected.
    let mut huge = vec![0u8; 6 + (8_000 + 1) * 2];
    huge[0] = AUDIO;
    huge[1..5].copy_from_slice(&8_000u32.to_le_bytes());
    huge[5] = 1;
    assert_eq!(decode_audio(&huge), None);
}

#[test]
fn opus_decode_rejects_invalid_headers_and_caps_64_speakers() {
    let mut opus = Opus::default();
    let peer = PeerId([1; 16]);
    assert_eq!(opus.decode(peer, &[]), None);
    assert_eq!(opus.decode(peer, &[OPUS; 8]), None);
    assert_eq!(opus.decode(peer, &[AUDIO; 12]), None);

    // Encode a real 20ms 16 kHz mono frame.
    let frame = Frame {
        rate: 16_000,
        channels: 1,
        samples: vec![500; 320],
    };
    let pkt = opus.encode(&frame).expect("encode valid opus frame");

    // Corrupt channels or frame sample count in header.
    let mut bad_ch = pkt.clone();
    bad_ch[5] = 3;
    assert_eq!(opus.decode(peer, &bad_ch), None);
    let mut bad_n = pkt.clone();
    bad_n[6..8].copy_from_slice(&123u16.to_le_bytes());
    assert_eq!(opus.decode(peer, &bad_n), None);

    // Fill all 64 speaker decoder slots; the 65th is dropped until one is forgotten.
    for i in 0u8..64 {
        let p = PeerId([i; 16]);
        assert!(opus.decode(p, &pkt).is_some(), "slot {i} should decode");
    }
    let extra = PeerId([200; 16]);
    assert!(opus.decode(extra, &pkt).is_none());
    opus.forget(&PeerId([0; 16]));
    assert!(opus.decode(extra, &pkt).is_some());
}

#[test]
fn pan_gains_and_to_stereo_handle_extremes_and_non_finite() {
    assert_eq!(pan_gains(0.0), [1.0, 1.0]);
    assert_eq!(pan_gains(-1.0), [1.0, 0.25]);
    assert_eq!(pan_gains(1.0), [0.25, 1.0]);
    assert_eq!(pan_gains(-5.0), [1.0, 0.25]);
    assert_eq!(pan_gains(5.0), [0.25, 1.0]);
    assert_eq!(pan_gains(f32::NAN), [1.0, 1.0]);
    assert_eq!(pan_gains(f32::INFINITY), [1.0, 1.0]);

    let mono = Frame {
        rate: DEVICE_RATE,
        channels: 1,
        samples: vec![100, -200, 300],
    };
    assert_eq!(to_stereo(&mono), vec![[100, 100], [-200, -200], [300, 300]]);

    let stereo = Frame {
        rate: DEVICE_RATE,
        channels: 2,
        samples: vec![10, 20, -30, 40],
    };
    assert_eq!(to_stereo(&stereo), vec![[10, 20], [-30, 40]]);
}

#[test]
fn scaled_clamps_saturation_and_resample_handles_edge_cases() {
    assert_eq!(scaled(&[100, -200, 30_000, -30_000], 0.0), vec![0, 0, 0, 0]);
    assert_eq!(
        scaled(&[100, -200, 30_000, -30_000], 2.0),
        vec![200, -400, i16::MAX, i16::MIN]
    );

    let empty = Frame {
        rate: 16_000,
        channels: 1,
        samples: vec![],
    };
    assert!(resample(&empty, 16_000).is_empty());

    let zero_rate = Frame {
        rate: 0,
        channels: 1,
        samples: vec![10, 20],
    };
    assert!(resample(&zero_rate, 16_000).is_empty());

    // Stereo downmix at same rate averages L and R.
    let stereo = Frame {
        rate: 16_000,
        channels: 2,
        samples: vec![100, 300, -200, 200],
    };
    assert_eq!(resample(&stereo, 16_000), vec![200, 0]);

    // 2x downsample and 2x upsample preserve expected sample counts.
    let f32k = Frame {
        rate: 32_000,
        channels: 1,
        samples: vec![1000; 640],
    };
    let down = resample(&f32k, 16_000);
    assert_eq!(down.len(), 320);
    assert!(down.iter().all(|&s| s == 1000));

    let f8k = Frame {
        rate: 8_000,
        channels: 1,
        samples: vec![500; 160],
    };
    let up = resample(&f8k, 16_000);
    assert_eq!(up.len(), 320);
    assert!(up.iter().all(|&s| s == 500));
}

#[test]
fn room_routing_filters_muting_blocking_and_peer_left() {
    let p1 = PeerId([1; 16]);
    let p2 = PeerId([2; 16]);
    let p3 = PeerId([3; 16]);
    let mut r = Room::new(false, false);
    r.members.insert(p1);
    r.members.insert(p2);
    r.members.insert(p3);

    assert_eq!(r.audio_to(), vec![p1, p2, p3]);
    assert_eq!(r.data_to(), vec![p1, p2, p3]);
    assert!(r.hears(p1));

    // Blocking removes a peer from audio_to, data_to, and hears.
    r.blocked.insert(p2);
    assert_eq!(r.audio_to(), vec![p1, p3]);
    assert_eq!(r.data_to(), vec![p1, p3]);
    assert!(!r.hears(p2));

    // Explicit send_to and hear filters narrow routing further.
    r.send_to = Some(HashSet::from([p1, p2]));
    r.hear = Some(HashSet::from([p1, p3]));
    assert_eq!(r.audio_to(), vec![p1]);
    assert!(r.hears(p1));
    assert!(r.hears(p3));

    // Muting a peer stops hearing them; receiving = false stops hearing everyone.
    r.muted.insert(p1);
    assert!(!r.hears(p1));
    r.receiving = false;
    assert!(!r.hears(p3));

    // peer_left emits Speaking(false) if heard, then Left, and returns false if absent.
    r.heard.insert(p1, Instant::now());
    assert!(r.peer_left(p1));
    assert!(!r.peer_left(p1));
    assert!(matches!(
        r.events.pop_front(),
        Some(RoomEvent::Speaking(p, false)) if p == p1
    ));
    assert!(matches!(
        r.events.pop_front(),
        Some(RoomEvent::Left(p)) if p == p1
    ));
}

#[test]
fn set_sending_volume_and_set_pan_sanitize_non_finite_and_clamp() {
    let room = format!("pan-vol-{}", std::process::id());
    let peer = PeerId([9; 16]);
    crate::sys::lock(&S)
        .rooms
        .insert(room.clone(), Room::new(false, false));

    assert!(set_sending_volume(&room, 0.0));
    with_room(&room, |r| assert_eq!(r.volume_in, 0.0));
    assert!(set_sending_volume(&room, 50.0));
    with_room(&room, |r| assert_eq!(r.volume_in, 1.0));
    assert!(set_sending_volume(&room, 250.0));
    with_room(&room, |r| assert_eq!(r.volume_in, 2.0));
    assert!(set_sending_volume(&room, f32::NAN));
    with_room(&room, |r| assert_eq!(r.volume_in, 1.0));

    assert!(set_pan(&room, peer, -3.5));
    with_room(&room, |r| assert_eq!(r.peer_pan.get(&peer), Some(&-1.0)));
    assert!(set_pan(&room, peer, 4.2));
    with_room(&room, |r| assert_eq!(r.peer_pan.get(&peer), Some(&1.0)));
    assert!(set_pan(&room, peer, f32::INFINITY));
    with_room(&room, |r| assert_eq!(r.peer_pan.get(&peer), Some(&0.0)));

    crate::sys::lock(&S).rooms.remove(&room);
}

#[test]
fn mute_and_block_flush_queued_playback_buffers() {
    let room = format!("flush-test-{}", std::process::id());
    let p1 = PeerId([31; 16]);
    let p2 = PeerId([32; 16]);
    crate::sys::lock(&S)
        .rooms
        .insert(room.clone(), Room::new(false, false));

    // Muting a single peer flushes only that peer's queued audio.
    devices::seed_queue_for_test(&room, p1);
    devices::seed_queue_for_test(&room, p2);
    assert!(set_receiving(&room, Some(p1), false));
    assert!(!devices::has_queued_for_test(&room, p1));
    assert!(devices::has_queued_for_test(&room, p2));

    // Blocking a peer flushes its queued audio.
    assert!(set_blocked(&room, p2, true));
    assert!(!devices::has_queued_for_test(&room, p2));

    // Disabling room receiving flushes all peers in the room.
    devices::seed_queue_for_test(&room, p1);
    devices::seed_queue_for_test(&room, p2);
    assert!(set_receiving(&room, None, false));
    assert!(!devices::has_queued_for_test(&room, p1));
    assert!(!devices::has_queued_for_test(&room, p2));

    // Global overlay mute flushes the peer across rooms.
    devices::seed_queue_for_test(&room, p1);
    set_player_muted(p1, true);
    assert!(!devices::has_queued_for_test(&room, p1));
    set_player_muted(p1, false);

    // `mix_into` zeroes `dst` on the empty fast path.
    let mut dst = [1234i16; FRAME * 2];
    devices::mix_into(&mut dst);
    assert!(dst.iter().all(|&s| s == 0));

    // Active queued frames are summed across peers, drained, and clamped identically.
    devices::seed_queue_for_test(&room, p1);
    devices::seed_queue_for_test(&room, p2);
    let mut mixed = [999i16; FRAME * 2];
    devices::mix_into(&mut mixed);
    assert_eq!(mixed[0], 200);
    assert_eq!(mixed[1], 200);
    assert!(mixed[2..].iter().all(|&s| s == 0));
    assert!(!devices::has_queued_for_test(&room, p1));
    assert!(!devices::has_queued_for_test(&room, p2));

    // Subsequent call after draining hits the empty fast path and zeroes again.
    devices::mix_into(&mut mixed);
    assert!(mixed.iter().all(|&s| s == 0));

    crate::sys::lock(&S).rooms.remove(&room);
}
