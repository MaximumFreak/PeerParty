use super::codec::*;
use super::*;

fn encode_join(id: &str, version: &str, player_count: i32) -> Vec<u8> {
    let mut w = BitWriter::new();
    w.write_u8(MSG_JOIN);
    w.write_bool(false);
    w.write_u16(id.len() as u16);
    for b in id.as_bytes() {
        w.write_u8(*b);
    }
    w.write_bool(false);
    w.write_u16(version.len() as u16);
    for b in version.as_bytes() {
        w.write_u8(*b);
    }
    w.write_i32(player_count);
    w.finish()
}

#[test]
fn probe_decodes_captured_v122_join_packet() {
    let raw: [u8; 53] = [
        0x01, 0x48, 0x00, 0xca, 0x60, 0x70, 0x64, 0x72, 0x70, 0x6e, 0x70, 0x5a, 0x72, 0x66, 0x72,
        0xca, 0x5a, 0x68, 0x68, 0x62, 0xc6, 0x5a, 0xc4, 0x60, 0x6a, 0xc4, 0x5a, 0x62, 0x6c, 0xc2,
        0xc2, 0x6a, 0xcc, 0xc4, 0x68, 0x64, 0x6a, 0x72, 0x68, 0x1c, 0x00, 0xc4, 0xb8, 0xc8, 0xb8,
        0xc8, 0xb8, 0xc0, 0x04, 0x00, 0x00, 0x00, 0x00,
    ];
    assert_eq!(
        probe_event_100(&raw),
        Probe::SupportedJoin {
            version: "1.2.2.0".to_string()
        }
    );
}

#[test]
fn decode_inputs_parses_captured_v122_event_102_packet() {
    let raw: [u8; 43] = [
        0x00, 0x78, 0x00, 0x00, 0x00, 0x1b, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xe4, 0x01, 0x00, 0x00, 0x6c, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ];
    let inputs = decode_inputs(&raw);
    assert_eq!(inputs.len(), 2);
    assert_eq!(inputs[0].player_index, 0);
    assert_eq!(inputs[0].tick, 120);
    assert_eq!(inputs[0].data.as_ref().map(Vec::len), Some(13));
    assert_eq!(inputs[0].rpc, None);
    assert_eq!(inputs[0].flags, 0);
    assert_eq!(inputs[1].player_index, 0);
    assert_eq!(inputs[1].tick, 121);
    assert_eq!(inputs[1].data.as_ref().map(Vec::len), Some(13));
    assert_eq!(inputs[1].rpc, None);
    assert_eq!(inputs[1].flags, 0);
    // Round-trip must reproduce the exact captured wire bytes.
    assert_eq!(encode_inputs(&inputs), raw);
}

#[test]
fn handshake_and_two_player_verified_ticks() {
    let mut p = Plugin::new();
    let mut log = Vec::new();

    // Actor 1 joins -> gets Joined([0]), SessionConfig(req), RuntimeConfig(req).
    let out = p.handle(
        1,
        PROTOCOL_EVENT,
        &encode_join("client-1", "1.2.2.0", 1),
        1000,
        &mut log,
    );
    assert_eq!(out.len(), 3);
    assert_eq!(out[0].payload[0], MSG_JOINED);
    assert_eq!(out[1].payload[0], MSG_SESSION_CONFIG);
    assert_eq!(out[2].payload[0], MSG_RUNTIME_CONFIG);

    // Actor 2 joins before configs arrive -> gets Joined([1]) only.
    let out2 = p.handle(
        2,
        PROTOCOL_EVENT,
        &encode_join("client-2", "1.2.2.0", 1),
        1010,
        &mut log,
    );
    assert_eq!(out2.len(), 1);
    assert_eq!(out2[0].payload[0], MSG_JOINED);

    // Actor 1 sends SessionConfig (full 1.2.2.0 layout) + RuntimeConfig packed in one packet.
    let mut combined = BitWriter::new();
    combined.write_u8(MSG_SESSION_CONFIG);
    combined.write_bool(false); // Requested = false
    combined.write_bool(false); // is_null = false
    combined.write_i32(2); // PlayerCount = 2
    combined.write_i32(0); // _BW_COMPAT_InputDelay
    for _ in 0..5 {
        combined.write_bool(false); // 5 bool flags
    }
    for v in [
        0, 60, 100, // InputDelayMin, InputDelayMax, InputDelayPingStart
        60, 60, 60, 2,
        8, // UpdateFPS, ChecksumInterval, RollbackWindow, InputPacking, InputHardTolerance
        3, 10, 1, 4, 1, 1, 100, 100, 300, // stagger..TimeScalePingMax
    ] {
        combined.write_i32(v);
    }
    combined.write_bool(false); // 1.2.2+ flag
    combined.write_u8(MSG_RUNTIME_CONFIG);
    combined.write_bool(false);
    combined.write_bytes(Some(&[1, 2, 3, 4]));
    let out_rc = p.handle(1, PROTOCOL_EVENT, &combined.finish(), 1030, &mut log);
    assert_eq!(out_rc.len(), 2);
    assert_eq!(out_rc[0].to, 1);
    assert_eq!(out_rc[1].to, 2);
    assert_eq!(out_rc[0].payload[0], MSG_SIMULATION_START);

    // Both players submit tick 1 inputs -> immediately verified and broadcast to both.
    let inp1 = encode_inputs(&[TickInput {
        tick: 1,
        player_index: 0,
        rpc: None,
        data: Some(vec![0xaa, 0xbb]),
        flags: FLAG_REPEATABLE,
    }]);
    assert!(p.handle(1, INPUT_EVENT, &inp1, 1040, &mut log).is_empty());

    let inp2 = encode_inputs(&[TickInput {
        tick: 1,
        player_index: 1,
        rpc: None,
        data: Some(vec![0xcc, 0xdd]),
        flags: 0,
    }]);
    let verified = p.handle(2, INPUT_EVENT, &inp2, 1045, &mut log);
    assert_eq!(verified.len(), 2);
    assert_eq!(verified[0].code, VERIFIED_INPUT_EVENT);
    let decoded = decode_inputs(&verified[0].payload);
    assert_eq!(decoded.len(), 2);
    assert_eq!(decoded[0].data.as_deref(), Some(&[0xaa, 0xbb][..]));
    assert_eq!(decoded[1].data.as_deref(), Some(&[0xcc, 0xdd][..]));

    // Actor 2 leaves; actor 1 submits tick 2 -> verified immediately with slot 1 marked PlayerNotPresent.
    p.left(2, &mut log);
    let inp1_t2 = encode_inputs(&[TickInput {
        tick: 2,
        player_index: 0,
        rpc: None,
        data: Some(vec![0x11]),
        flags: 0,
    }]);
    let verified2 = p.handle(1, INPUT_EVENT, &inp1_t2, 1060, &mut log);
    assert_eq!(verified2.len(), 1);
    let decoded2 = decode_inputs(&verified2[0].payload);
    assert_eq!(decoded2.len(), 2);
    assert_ne!(decoded2[1].flags & FLAG_PLAYER_NOT_PRESENT, 0);
}

#[test]
fn config_request_fails_over_when_first_peer_leaves() {
    let mut p = Plugin::new();
    let mut log = Vec::new();

    let out1 = p.handle(
        1,
        PROTOCOL_EVENT,
        &encode_join("c1", "1.2.2.0", 1),
        1000,
        &mut log,
    );
    assert_eq!(out1.len(), 3);

    let out2 = p.handle(
        2,
        PROTOCOL_EVENT,
        &encode_join("c2", "1.2.2.0", 1),
        1010,
        &mut log,
    );
    assert_eq!(out2.len(), 1);

    // Actor 1 disconnects before replying with configs -> actor 2 must be prompted.
    let failover = p.left(1, &mut log);
    assert_eq!(failover.len(), 2);
    assert_eq!(failover[0].to, 2);
    assert_eq!(failover[0].payload[0], MSG_SESSION_CONFIG);
    assert_eq!(failover[1].to, 2);
    assert_eq!(failover[1].payload[0], MSG_RUNTIME_CONFIG);
}

#[test]
fn join_rejects_when_slots_exhausted_and_bounds_player_data_and_repeatable_order() {
    let mut p = Plugin::new();
    let mut log = Vec::new();

    // Fill all MAX_SLOTS with actor 1.
    let out1 = p.handle(
        1,
        PROTOCOL_EVENT,
        &encode_join("c1", "1.2.1.3", MAX_SLOTS as i32),
        1000,
        &mut log,
    );
    assert_eq!(out1[0].payload[0], MSG_JOINED);

    // Actor 2 exceeds MAX_SLOTS -> Joined(confirmed = false, []).
    let out2 = p.handle(
        2,
        PROTOCOL_EVENT,
        &encode_join("c2", "1.2.1.3", 1),
        1010,
        &mut log,
    );
    assert_eq!(out2.len(), 1);
    let mut r = BitReader::new(&out2[0].payload);
    assert_eq!(r.read_u8(), Some(MSG_JOINED));
    assert_eq!(r.read_bool(), Some(false));
    assert!(!p.peers.contains_key(&2));

    // Out-of-bounds SetPlayerData index is ignored.
    let bad_pd = encode_set_player_data(999, Some(&[1, 2]));
    assert!(
        p.handle(1, SIMULATION_EVENT, &bad_pd, 1020, &mut log)
            .is_empty()
    );
    assert!(p.player_data.is_empty());

    // Out-of-order repeatable input does not overwrite a newer tick's repeatable data.
    let newer_inp = encode_inputs(&[TickInput {
        tick: 5,
        player_index: 0,
        rpc: None,
        data: Some(vec![0x55]),
        flags: FLAG_REPEATABLE | FLAG_PLAYER_NOT_PRESENT,
    }]);
    let older_inp = encode_inputs(&[TickInput {
        tick: 3,
        player_index: 0,
        rpc: None,
        data: Some(vec![0x33]),
        flags: FLAG_REPEATABLE,
    }]);
    p.handle(1, INPUT_EVENT, &newer_inp, 1030, &mut log);
    p.handle(1, INPUT_EVENT, &older_inp, 1035, &mut log);
    let cached = p.last_repeatable.get(&0);
    assert_eq!(cached.map(|i| i.tick), Some(5));
    assert_eq!(cached.and_then(|i| i.data.as_deref()), Some(&[0x55][..]));
    assert_eq!(cached.map(|i| i.flags & FLAG_PLAYER_NOT_PRESENT), Some(0));
}

fn sample_v3_config(player_count: i32, input_fixed_size: i32) -> SessionConfigV3 {
    SessionConfigV3 {
        player_count,
        lockstep_simulation: false,
        input_delta_compression: true, // server must force this false in SimulationStart
        input_delay_min: 2,
        input_delay_max: 60,
        input_delay_ping_start: 100,
        update_fps: 60,
        checksum_interval: 60,
        rollback_window: 60,
        input_hard_tolerance: 8,
        input_redundancy: 3,
        input_repeat_max_distance: 10,
        session_start_timeout: 1,
        time_correction_rate: 4,
        min_time_correction_frames: 1,
        min_offset_correction_diff: 1,
        time_scale_min: 100,
        time_scale_ping_min: 100,
        time_scale_ping_max: 300,
        checksum_cross_platform_determinism: false,
        input_fixed_size,
    }
}

fn encode_start_request(
    id: &str,
    version: &str,
    initial_tick: i32,
    cfg: &SessionConfigV3,
    runtime_cfg: &[u8],
) -> Vec<u8> {
    let mut w = BitWriter::new();
    w.write_u8(MSG_START_REQUEST);
    w.write_string(Some(id));
    w.write_string(Some(version));
    w.write_i32(initial_tick);
    cfg.write(&mut w);
    w.write_bytes(Some(runtime_cfg));
    w.finish()
}

fn encode_v3_client_input(player_index: u8, tick: i32, data: &[u8], flags: u8) -> Vec<u8> {
    let mut w = BitWriter::new();
    w.write_u8(player_index);
    w.write_i32(tick);
    w.write_raw_bytes(data);
    w.write_bool(false); // ignoreRpc = true
    w.write_u8(flags);
    w.finish()
}

fn decode_v3_verified_packet(bytes: &[u8]) -> (i32, usize, usize, i32, Vec<TickInput>) {
    let mut r = BitReader::new(bytes);
    let max_ping = r.read_i32().expect("max_ping");
    let _server_time = r.read_f64().expect("server_time");
    let _server_time_scale = r.read_f64().expect("server_time_scale");
    let player_count = r.read_bits(8).expect("player_count") as usize;
    let fixed_size = r.read_bits(10).expect("fixed_size") as usize;
    // RoundToByte
    let rem = r.bit_pos() % 8;
    if rem != 0 {
        let _ = r.read_bits(8 - rem);
    }
    let tick = r.read_i32().expect("tick");
    let is_complete = r.read_bool().expect("is_complete");
    assert!(is_complete);
    let mask = r.read_bits(player_count).expect("mask");
    let mut slots = Vec::new();
    let mut items = Vec::new();
    for p in 0..player_count {
        if (mask >> p) & 1 != 0 {
            slots.push(p as i32);
            let absent = r.read_bool().expect("absent");
            if absent {
                items.push(TickInput {
                    tick,
                    player_index: p as i32,
                    rpc: None,
                    data: None,
                    flags: FLAG_REPEATABLE | FLAG_PLAYER_NOT_PRESENT,
                });
            } else {
                let has_data = r.read_bool().expect("has_data");
                let data = if has_data {
                    Some(r.read_raw_bytes(fixed_size).expect("fixed data"))
                } else {
                    None
                };
                let flags = r.read_bits(4).expect("flags") as u8;
                items.push(TickInput {
                    tick,
                    player_index: p as i32,
                    rpc: None,
                    data,
                    flags,
                });
            }
        }
    }
    for item in &mut items {
        if item.flags == (FLAG_REPEATABLE | FLAG_PLAYER_NOT_PRESENT)
            && item.data.is_none()
            && item.rpc.is_none()
        {
            continue;
        }
        item.rpc = r.read_bytes().expect("rpc");
    }
    (max_ping, player_count, fixed_size, tick, items)
}

#[test]
fn v3_probe_start_request_add_player_command_inputs_and_late_snapshot() {
    let cfg = sample_v3_config(2, 4);
    let req1 = encode_start_request("client-1", "3.0.1.0", 0, &cfg, &[0xde, 0xad]);
    assert_eq!(
        probe_event_100(&req1),
        Probe::SupportedJoin {
            version: "3.0.1.0".to_string()
        }
    );

    let mut p = Plugin::new();
    let mut log = Vec::new();

    // Actor 1 sends StartRequest -> gets SimulationStart with InputDeltaCompression=false.
    let out1 = p.handle(1, PROTOCOL_EVENT, &req1, 1000, &mut log);
    assert_eq!(out1.len(), 1);
    assert_eq!(out1[0].to, 1);
    let mut sr = BitReader::new(&out1[0].payload);
    assert_eq!(sr.read_u8(), Some(MSG_SIMULATION_START));
    assert_eq!(sr.read_bool(), Some(false)); // Reconnect
    assert_eq!(sr.read_f64(), Some(0.0)); // ServerTime
    assert_eq!(sr.read_bool(), Some(false)); // WaitingForSnapshot
    assert_eq!(sr.read_bytes(), Some(Some(vec![0xde, 0xad])));
    let echoed_cfg = SessionConfigV3::read(&mut sr).expect("cfg").expect("some");
    assert!(!echoed_cfg.input_delta_compression);
    assert_eq!(echoed_cfg.input_fixed_size, 4);

    // Actor 1 sends AddPlayer(slot=0, data=[7, 8]).
    let mut add1 = BitWriter::new();
    add1.write_u8(MSG_SET_PLAYER_DATA);
    add1.write_i32(0);
    add1.write_bytes(Some(&[7, 8]));
    assert!(
        p.handle(1, PROTOCOL_EVENT, &add1.finish(), 1010, &mut log)
            .is_empty()
    );

    // Actor 1 sends input for tick 60 (RollbackWindow) -> verified tick 60 emitted with AddPlayer RPC.
    let inp1 = encode_v3_client_input(0, 60, &[1, 2, 3, 4], FLAG_REPEATABLE);
    let out_t60 = p.handle(1, INPUT_EVENT, &inp1, 1020, &mut log);
    assert_eq!(out_t60.len(), 1);
    assert_eq!(out_t60[0].code, INPUT_EVENT);
    let (_ping, pc, fs, tick, items) = decode_v3_verified_packet(&out_t60[0].payload);
    assert_eq!((pc, fs, tick), (2, 4, 60));
    assert_eq!(items[0].data.as_deref(), Some(&[1, 2, 3, 4][..]));
    assert_eq!(items[0].flags & FLAG_COMMAND, 0);
    // AddPlayer RPC = [actor=1 LE][slot=0 LE][7, 8]
    assert_eq!(
        items[0].rpc.as_deref(),
        Some(&[1, 0, 0, 0, 0, 0, 0, 0, 7, 8][..])
    );
    assert_eq!(items[1].flags, FLAG_REPEATABLE | FLAG_PLAYER_NOT_PRESENT);

    // Actor 1 sends Command(slot=0, predicted=61, data=[9, 9]) + tick 61 input.
    let mut cmd = BitWriter::new();
    cmd.write_u8(MSG_COMMAND);
    cmd.write_i32(0);
    cmd.write_i32(61);
    cmd.write_bytes(Some(&[9, 9]));
    p.handle(1, PROTOCOL_EVENT, &cmd.finish(), 1030, &mut log);
    let inp1_61 = encode_v3_client_input(0, 61, &[5, 6, 7, 8], 0);
    let out_t61 = p.handle(1, INPUT_EVENT, &inp1_61, 1035, &mut log);
    let (_, _, _, tick61, items61) = decode_v3_verified_packet(&out_t61[0].payload);
    assert_eq!(tick61, 61);
    assert_ne!(items61[0].flags & FLAG_COMMAND, 0);
    assert_eq!(items61[0].rpc.as_deref(), Some(&[9, 9][..]));

    // Actor 2 joins late -> gets SimulationStart(WaitingForSnapshot=true) and actor 1 gets FrameSnapshotRequest.
    let req2 = encode_start_request("client-2", "3.0.1.0", 0, &cfg, &[0xde, 0xad]);
    let out2 = p.handle(2, PROTOCOL_EVENT, &req2, 1050, &mut log);
    assert_eq!(out2.len(), 2);
    assert_eq!(out2[0].to, 2);
    assert_eq!(out2[1].to, 1);
    assert_eq!(out2[1].payload[0], MSG_FRAME_SNAPSHOT_REQUEST);

    // Actor 1 replies with FrameSnapshot(tick=60, last=true) -> relayed to actor 2,
    // clearing waiting_for_snapshot and replaying verified tick 61 from history.
    let snap = encode_frame_snapshot(60, 3, true, Some(&[0xaa, 0xbb, 0xcc]));
    let snap_out = p.handle(1, PROTOCOL_EVENT, &snap, 1060, &mut log);
    assert_eq!(snap_out.len(), 2);
    assert_eq!(snap_out[0].to, 2);
    assert_eq!(snap_out[0].payload[0], MSG_FRAME_SNAPSHOT);
    assert_eq!(snap_out[1].to, 2);
    assert_eq!(snap_out[1].code, INPUT_EVENT);
    let (_, _, _, replayed_tick, _) = decode_v3_verified_packet(&snap_out[1].payload);
    assert_eq!(replayed_tick, 61);
    assert!(!p.peers[&2].waiting_for_snapshot);
}

#[test]
fn v3_review_edge_cases_snapshot_failover_guards_and_slot_cleanup() {
    let mut p = Plugin::new();
    let mut log = Vec::new();
    let cfg = sample_v3_config(4, 4);

    // Start session with actors 1 and 2 running past start tick.
    let req1 = encode_start_request("c1", "3.0.1.0", 0, &cfg, &[1]);
    let _ = p.handle(1, PROTOCOL_EVENT, &req1, 1000, &mut log);
    let req2 = encode_start_request("c2", "3.0.1.0", 0, &cfg, &[1]);
    let _ = p.handle(2, PROTOCOL_EVENT, &req2, 1005, &mut log);

    // Stray v1.2 MSG_JOIN must be ignored in V3 mode.
    let mut v12_join = BitWriter::new();
    v12_join.write_u8(MSG_JOIN);
    v12_join.write_string(Some("legacy"));
    v12_join.write_string(Some("1.2.4"));
    v12_join.write_i32(1);
    let join_out = p.handle(9, PROTOCOL_EVENT, &v12_join.finish(), 1006, &mut log);
    assert!(join_out.is_empty());
    assert!(!p.peers.contains_key(&9));

    // Oversized AddPlayer data must be rejected without assigning a slot.
    let mut big_add = BitWriter::new();
    big_add.write_u8(MSG_SET_PLAYER_DATA);
    big_add.write_i32(0);
    let big_buf = vec![0xabu8; u16::MAX as usize - 4];
    big_add.write_bytes(Some(&big_buf));
    let big_out = p.handle(1, PROTOCOL_EVENT, &big_add.finish(), 1007, &mut log);
    assert_eq!(big_out.len(), 1);
    assert_eq!(big_out[0].payload[0], MSG_ADD_PLAYER_FAILED);
    assert!(p.v3_slots.iter().all(Option::is_none));

    // Advance one tick so actor 3 needs a snapshot on late join.
    let mut add1 = BitWriter::new();
    add1.write_u8(MSG_SET_PLAYER_DATA);
    add1.write_i32(0);
    add1.write_bytes(Some(&[1]));
    let _ = p.handle(1, PROTOCOL_EVENT, &add1.finish(), 1010, &mut log);
    let inp60 = encode_v3_client_input(0, 60, &[1, 2, 3, 4], 0);
    let _ = p.handle(1, INPUT_EVENT, &inp60, 1015, &mut log);
    // Buffer a future tick input on slot 0, then remove actor 1's slot -> pending_inputs pruned.
    let inp65 = encode_v3_client_input(0, 65, &[9, 9, 9, 9], 0);
    let _ = p.handle(1, INPUT_EVENT, &inp65, 1016, &mut log);
    assert!(
        p.pending_inputs
            .get(&65)
            .is_some_and(|m| m.contains_key(&0))
    );
    let mut rem1 = BitWriter::new();
    rem1.write_u8(MSG_REMOVE_PLAYER);
    rem1.write_i32(0);
    let _ = p.handle(1, PROTOCOL_EVENT, &rem1.finish(), 1017, &mut log);
    assert!(
        p.pending_inputs
            .get(&65)
            .is_none_or(|m| !m.contains_key(&0))
    );

    // Actor 3 late-joins -> snapshot requested from actor 1.
    let req3 = encode_start_request("c3", "3.0.1.0", 0, &cfg, &[1]);
    let out3 = p.handle(3, PROTOCOL_EVENT, &req3, 1020, &mut log);
    assert_eq!(out3.len(), 2);
    assert_eq!(out3[1].to, 1);
    assert_eq!(out3[1].payload[0], MSG_FRAME_SNAPSHOT_REQUEST);
    assert_eq!(p.peers[&3].snapshot_source, Some(1));

    // Actor 1 disconnects before replying -> snapshot request re-issued to actor 2.
    let left_out = p.left(1, &mut log);
    assert_eq!(left_out.len(), 1);
    assert_eq!(left_out[0].to, 2);
    assert_eq!(left_out[0].payload[0], MSG_FRAME_SNAPSHOT_REQUEST);
    assert!(p.peers[&3].waiting_for_snapshot);
    assert_eq!(p.peers[&3].snapshot_source, Some(2));
}

#[test]
fn v3_add_player_rejects_full_rpc_queue_without_leaking_slot() {
    let mut p = Plugin::new();
    let mut log = Vec::new();
    let cfg = sample_v3_config(2, 4);

    let req1 = encode_start_request("c1", "3.0.1.0", 0, &cfg, &[1]);
    let _ = p.handle(1, PROTOCOL_EVENT, &req1, 1000, &mut log);

    let queue = p.v3_pending_rpcs.entry(0).or_default();
    for i in 0..MAX_PENDING_RPCS_PER_SLOT {
        queue.push_back((vec![i as u8], true));
    }

    let mut add = BitWriter::new();
    add.write_u8(MSG_SET_PLAYER_DATA);
    add.write_i32(0);
    add.write_bytes(Some(&[1, 2]));
    let out = p.handle(1, PROTOCOL_EVENT, &add.finish(), 1010, &mut log);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].payload[0], MSG_ADD_PLAYER_FAILED);
    assert!(p.v3_slots[0].is_none());
    assert!(p.peers[&1].slots.is_empty());
}

#[test]
fn v12_set_player_data_requires_peer_membership_and_slot_ownership() {
    let mut p = Plugin::new();
    let mut log = Vec::new();

    let _ = p.handle(
        1,
        PROTOCOL_EVENT,
        &encode_join("c1", "1.2.2.0", 1),
        1000,
        &mut log,
    );
    let _ = p.handle(
        2,
        PROTOCOL_EVENT,
        &encode_join("c2", "1.2.2.0", 1),
        1010,
        &mut log,
    );

    let spoof = encode_set_player_data(0, Some(&[0xde, 0xad]));
    // Non-member cannot set player data.
    assert!(
        p.handle(9, SIMULATION_EVENT, &spoof, 1020, &mut log)
            .is_empty()
    );
    assert!(p.player_data.is_empty());

    // Member who does not own slot 0 cannot overwrite slot 0.
    assert!(
        p.handle(2, SIMULATION_EVENT, &spoof, 1021, &mut log)
            .is_empty()
    );
    assert!(p.player_data.is_empty());

    // Slot owner can set its own player data and it broadcasts to all peers.
    let valid = encode_set_player_data(0, Some(&[0xca, 0xfe]));
    let out = p.handle(1, SIMULATION_EVENT, &valid, 1022, &mut log);
    assert_eq!(out.len(), 2);
    assert_eq!(
        p.player_data.get(&0).and_then(|v| v.as_deref()),
        Some(&[0xca, 0xfe][..])
    );
}

#[test]
fn v12_configs_and_v3_snapshots_reject_unauthorized_senders() {
    // v1.2: only the requested peer may supply SessionConfig/RuntimeConfig, and only pre-start.
    let mut p = Plugin::new();
    let mut log = Vec::new();
    let _ = p.handle(
        1,
        PROTOCOL_EVENT,
        &encode_join("c1", "1.2.2.0", 1),
        1000,
        &mut log,
    );
    let _ = p.handle(
        2,
        PROTOCOL_EVENT,
        &encode_join("c2", "1.2.2.0", 1),
        1010,
        &mut log,
    );

    let mut rc = BitWriter::new();
    rc.write_u8(MSG_RUNTIME_CONFIG);
    rc.write_bool(false);
    rc.write_bytes(Some(&[1, 2, 3]));
    let rc_pkt = rc.finish();
    // Non-member and non-requested peer ignored.
    assert!(
        p.handle(9, PROTOCOL_EVENT, &rc_pkt, 1020, &mut log)
            .is_empty()
    );
    assert!(
        p.handle(2, PROTOCOL_EVENT, &rc_pkt, 1021, &mut log)
            .is_empty()
    );
    assert!(p.runtime_config.is_none());
    // Designated peer accepted.
    assert!(
        p.handle(1, PROTOCOL_EVENT, &rc_pkt, 1022, &mut log)
            .is_empty()
    );
    assert_eq!(p.runtime_config.as_deref(), Some(&[1, 2, 3][..]));
    // After sim starts, config updates from designated peer are ignored.
    p.sim_start_ms = Some(1025);
    let mut rc2 = BitWriter::new();
    rc2.write_u8(MSG_RUNTIME_CONFIG);
    rc2.write_bool(false);
    rc2.write_bytes(Some(&[9, 9]));
    assert!(
        p.handle(1, PROTOCOL_EVENT, &rc2.finish(), 1030, &mut log)
            .is_empty()
    );
    assert_eq!(p.runtime_config.as_deref(), Some(&[1, 2, 3][..]));

    // v3: snapshot must come from a joined peer matching waiting peer's snapshot_source.
    let mut v3 = Plugin::new();
    let cfg = sample_v3_config(4, 4);
    let _ = v3.handle(
        1,
        PROTOCOL_EVENT,
        &encode_start_request("c1", "3.0.1.0", 0, &cfg, &[1]),
        2000,
        &mut log,
    );
    let _ = v3.handle(
        2,
        PROTOCOL_EVENT,
        &encode_start_request("c2", "3.0.1.0", 0, &cfg, &[1]),
        2005,
        &mut log,
    );
    let mut add1 = BitWriter::new();
    add1.write_u8(MSG_SET_PLAYER_DATA);
    add1.write_i32(0);
    add1.write_bytes(Some(&[1]));
    let _ = v3.handle(1, PROTOCOL_EVENT, &add1.finish(), 2010, &mut log);
    let _ = v3.handle(
        1,
        INPUT_EVENT,
        &encode_v3_client_input(0, 60, &[1, 2, 3, 4], 0),
        2015,
        &mut log,
    );
    let _ = v3.handle(
        3,
        PROTOCOL_EVENT,
        &encode_start_request("c3", "3.0.1.0", 0, &cfg, &[1]),
        2020,
        &mut log,
    );
    assert_eq!(v3.peers[&3].snapshot_source, Some(1));
    let snap = encode_frame_snapshot(60, 2, true, Some(&[0xaa, 0xbb]));
    // Non-member and wrong peer (2) cannot satisfy actor 3's snapshot.
    assert!(
        v3.handle(9, PROTOCOL_EVENT, &snap, 2025, &mut log)
            .is_empty()
    );
    assert!(
        v3.handle(2, PROTOCOL_EVENT, &snap, 2026, &mut log)
            .is_empty()
    );
    assert!(v3.peers[&3].waiting_for_snapshot);
    // Authorized snapshot_source (1) clears waiting_for_snapshot.
    let out = v3.handle(1, PROTOCOL_EVENT, &snap, 2027, &mut log);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].to, 3);
    assert!(!v3.peers[&3].waiting_for_snapshot);
}
