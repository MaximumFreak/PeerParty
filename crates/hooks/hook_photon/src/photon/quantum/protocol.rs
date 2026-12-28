use super::codec::*;
use super::*;

impl Plugin {
    pub(super) fn handle_protocol(
        &mut self,
        sender: i32,
        event_code: u8,
        bytes: &[u8],
        now: i64,
        log: &mut Vec<String>,
    ) -> Out {
        let mut out = Vec::new();
        let mut r = BitReader::new(bytes);
        let mut count = 0usize;
        while r.remaining() >= 8 && count < MAX_MSGS_PER_PACKET {
            let Some(msg_id) = r.read_u8() else {
                break;
            };
            count += 1;
            let keep_going = match msg_id {
                MSG_JOIN => self.on_join(sender, &mut r, now, log, &mut out),
                MSG_START_REQUEST => self.on_start_request(sender, &mut r, now, log, &mut out),
                MSG_SESSION_CONFIG => self.on_session_config(sender, &mut r, now, log, &mut out),
                MSG_RUNTIME_CONFIG => self.on_runtime_config(sender, &mut r, now, log, &mut out),
                MSG_SET_PLAYER_DATA => {
                    self.on_set_player_data(sender, event_code, &mut r, log, &mut out)
                }
                MSG_REMOVE_PLAYER => self.on_remove_player(sender, &mut r, log, &mut out),
                MSG_COMMAND => self.on_command(sender, &mut r),
                MSG_FRAME_SNAPSHOT_REQUEST => r.read_i32().is_some(),
                MSG_GAME_RESULT => false,
                MSG_RTT_UPDATE => {
                    let Some(rtt) = r.read_u32() else { break };
                    if let Some(peer) = self.peers.get_mut(&sender) {
                        peer.rtt = rtt;
                    }
                    true
                }
                MSG_TICK_CHECKSUM => self.on_tick_checksum(sender, &mut r, log),
                MSG_FRAME_SNAPSHOT => self.on_frame_snapshot(sender, &mut r, &mut out),
                MSG_CLOCK_CORRECT => r.read_f64().is_some() && r.read_f64().is_some(),
                MSG_DISCONNECT => r.read_string().is_some(),
                MSG_SIMULATION_STOP => r.read_i32().is_some(),
                MSG_JOINED | MSG_SIMULATION_START | MSG_TICK_CHECKSUM_ERROR => {
                    // Server-to-client messages; stop parsing this stream.
                    false
                }
                other => {
                    log.push(format!(
                        "gap: photon quantum unknown protocol message {other} from actor {sender} (event {event_code})"
                    ));
                    false
                }
            };
            if !keep_going {
                break;
            }
        }
        out
    }

    fn on_join(
        &mut self,
        sender: i32,
        r: &mut BitReader<'_>,
        now: i64,
        log: &mut Vec<String>,
        out: &mut Out,
    ) -> bool {
        if self.mode == ProtocolMode::V3 {
            return false;
        }
        if self.mode == ProtocolMode::Auto {
            self.mode = ProtocolMode::V1_2;
        }
        let Some(id) = r.read_string() else {
            return false;
        };
        let Some(ver) = r.read_string() else {
            return false;
        };
        let Some(req_players) = r.read_i32() else {
            return false;
        };
        let ver_str = ver.unwrap_or_default();
        if self.protocol_version.is_empty() {
            self.protocol_version = ver_str.clone();
        }
        if req_players <= 0 || req_players > MAX_SLOTS as i32 {
            log.push(format!(
                "photon quantum: rejecting actor {sender} join (invalid req_players={req_players}, max={MAX_SLOTS})"
            ));
            out.push(OutEvent {
                to: sender,
                code: PROTOCOL_EVENT,
                reliable: true,
                payload: encode_joined(false, &[]),
            });
            return true;
        }
        let req_count = req_players as usize;
        let slots = if let Some(existing) = self.peers.get(&sender) {
            existing.slots.clone()
        } else {
            let mut used = [false; MAX_SLOTS];
            for peer in self.peers.values() {
                for &s in &peer.slots {
                    if (0..MAX_SLOTS as i32).contains(&s) {
                        used[s as usize] = true;
                    }
                }
            }
            let assigned: Vec<i32> = (0..MAX_SLOTS)
                .filter(|&i| !used[i])
                .take(req_count)
                .map(|i| i as i32)
                .collect();
            if assigned.len() < req_count {
                log.push(format!(
                    "photon quantum: rejecting actor {sender} join (requested {req_count} slots, only {} free of {MAX_SLOTS})",
                    assigned.len()
                ));
                out.push(OutEvent {
                    to: sender,
                    code: PROTOCOL_EVENT,
                    reliable: true,
                    payload: encode_joined(false, &[]),
                });
                return true;
            }
            self.peers.insert(
                sender,
                PeerState {
                    slots: assigned.clone(),
                    started: false,
                    waiting_for_snapshot: false,
                    snapshot_source: None,
                    rtt: 0,
                },
            );
            assigned
        };
        log.push(format!(
            "photon quantum: actor {sender} joined (id={}, ver={}, slots={slots:?})",
            id.as_deref().unwrap_or(""),
            ver_str
        ));

        // Reply with Joined(Confirmed=true, PlayerSlots).
        out.push(OutEvent {
            to: sender,
            code: PROTOCOL_EVENT,
            reliable: true,
            payload: encode_joined(true, &slots),
        });

        // If simulation already started, send SimulationStart + cached player data right away.
        if let Some(start_ms) = self.sim_start_ms {
            let elapsed = now.saturating_sub(start_ms).max(0) as f64 / 1000.0;
            self.send_sim_start(sender, elapsed, out);
            for (&idx, data) in &self.player_data {
                out.push(OutEvent {
                    to: sender,
                    code: SIMULATION_EVENT,
                    reliable: true,
                    payload: encode_set_player_data(idx, data.as_deref()),
                });
            }
        } else if self.config_requested_from.is_none() {
            // Ask the first client for SessionConfig + RuntimeConfig.
            self.config_requested_from = Some(sender);
            if self.session_config_raw.is_none() {
                out.push(OutEvent {
                    to: sender,
                    code: PROTOCOL_EVENT,
                    reliable: true,
                    payload: encode_session_config_request(),
                });
            }
            if self.runtime_config.is_none() {
                out.push(OutEvent {
                    to: sender,
                    code: PROTOCOL_EVENT,
                    reliable: true,
                    payload: encode_runtime_config_request(),
                });
            }
        }
        true
    }

    fn on_start_request(
        &mut self,
        sender: i32,
        r: &mut BitReader<'_>,
        now: i64,
        log: &mut Vec<String>,
        out: &mut Out,
    ) -> bool {
        if self.mode == ProtocolMode::V1_2 {
            return false;
        }
        self.mode = ProtocolMode::V3;
        let Some(id) = r.read_string() else {
            return false;
        };
        let Some(ver) = r.read_string() else {
            return false;
        };
        let Some(initial_tick) = r.read_i32() else {
            return false;
        };
        let Some(session_cfg) = SessionConfigV3::read(r) else {
            return false;
        };
        let Some(runtime_cfg) = r.read_bytes() else {
            return false;
        };
        let ver_str = ver.unwrap_or_default();
        if self.protocol_version.is_empty() {
            self.protocol_version = ver_str.clone();
        }
        self.peers.entry(sender).or_insert_with(|| PeerState {
            slots: Vec::new(),
            started: false,
            waiting_for_snapshot: false,
            snapshot_source: None,
            rtt: 0,
        });
        if self.sim_start_ms.is_none() {
            let Some(mut cfg) = session_cfg else {
                log.push(format!(
                    "photon quantum v3: actor {sender} StartRequest missing SessionConfig"
                ));
                return true;
            };
            // Force uncompressed event 102 framing so server/client use SimpleSerialize
            // and DeterministicTickInputDecoder without delta-compression state.
            cfg.input_delta_compression = false;
            self.timing = cfg.to_timing();
            self.v3_slots = vec![None; self.timing.player_count as usize];
            self.v3_start_tick = if initial_tick > 0 {
                initial_tick.saturating_add(1)
            } else {
                cfg.rollback_window.clamp(1, 600)
            };
            self.next_verified_tick = self.v3_start_tick;
            self.sim_start_ms = Some(now);
            self.last_clock_ms = now;
            log.push(format!(
                "photon quantum v3: starting simulation from actor {sender} (id={}, ver={}, players={}, fps={}, rollback={}, fixed_size={}, start_tick={})",
                id.as_deref().unwrap_or(""),
                ver_str,
                self.timing.player_count,
                self.timing.update_fps,
                cfg.rollback_window,
                cfg.input_fixed_size,
                self.v3_start_tick,
            ));
            self.v3_config = Some(cfg);
            self.runtime_config = Some(runtime_cfg.unwrap_or_default());
            self.send_sim_start_v3(sender, 0.0, false, out);
        } else {
            let start_ms = self.sim_start_ms.unwrap_or(now);
            let elapsed = now.saturating_sub(start_ms).max(0) as f64 / 1000.0;
            let snapshot_source = self
                .peers
                .iter()
                .find(|&(&a, p)| a != sender && p.started && !p.waiting_for_snapshot)
                .map(|(&a, _)| a);
            let need_snapshot =
                self.next_verified_tick > self.v3_start_tick && snapshot_source.is_some();
            log.push(format!(
                "photon quantum v3: actor {sender} joined running session (id={}, ver={}, tick={}, need_snapshot={need_snapshot})",
                id.as_deref().unwrap_or(""),
                ver_str,
                self.next_verified_tick
            ));
            self.send_sim_start_v3(sender, elapsed, need_snapshot, out);
            if need_snapshot && let Some(src) = snapshot_source {
                if let Some(peer) = self.peers.get_mut(&sender) {
                    peer.snapshot_source = Some(src);
                }
                out.push(OutEvent {
                    to: src,
                    code: PROTOCOL_EVENT,
                    reliable: true,
                    payload: encode_frame_snapshot_request(0),
                });
            }
        }
        true
    }

    fn on_session_config(
        &mut self,
        sender: i32,
        r: &mut BitReader<'_>,
        now: i64,
        log: &mut Vec<String>,
        out: &mut Out,
    ) -> bool {
        if self.mode == ProtocolMode::V3 {
            return false;
        }
        let Some(requested) = r.read_bool() else {
            return false;
        };
        let Some((timing, raw_opt)) = read_session_config(r, &self.protocol_version) else {
            return false;
        };
        if self.sim_start_ms.is_some()
            || !self.peers.contains_key(&sender)
            || self.config_requested_from != Some(sender)
        {
            return true;
        }
        if !requested && let Some((raw_bits, bit_len)) = raw_opt {
            self.timing = timing;
            log.push(format!(
                "photon quantum: received SessionConfig from actor {sender} ({bit_len} bits, players={}, fps={}, hard_tol={})",
                self.timing.player_count,
                self.timing.update_fps,
                self.timing.input_hard_tolerance,
            ));
            self.session_config_raw = Some((raw_bits, bit_len));
            self.maybe_start_simulation(now, log, out);
        }
        true
    }

    fn on_runtime_config(
        &mut self,
        sender: i32,
        r: &mut BitReader<'_>,
        now: i64,
        log: &mut Vec<String>,
        out: &mut Out,
    ) -> bool {
        if self.mode == ProtocolMode::V3 {
            return false;
        }
        let Some(requested) = r.read_bool() else {
            return false;
        };
        let Some(cfg) = r.read_bytes() else {
            return false;
        };
        if self.sim_start_ms.is_some()
            || !self.peers.contains_key(&sender)
            || self.config_requested_from != Some(sender)
        {
            return true;
        }
        if !requested {
            let len = cfg.as_ref().map_or(0, Vec::len);
            log.push(format!(
                "photon quantum: received RuntimeConfig from actor {sender} ({len} bytes)"
            ));
            self.runtime_config = Some(cfg.unwrap_or_default());
            self.maybe_start_simulation(now, log, out);
        }
        true
    }

    fn on_set_player_data(
        &mut self,
        sender: i32,
        event_code: u8,
        r: &mut BitReader<'_>,
        log: &mut Vec<String>,
        out: &mut Out,
    ) -> bool {
        let Some(index) = r.read_i32() else {
            return false;
        };
        let Some(data) = r.read_bytes() else {
            return false;
        };
        if self.mode == ProtocolMode::V3 {
            // Quantum 3.x AddPlayer { PlayerSlot, Data }
            let player_slot = index;
            let raw_data = data.unwrap_or_default();
            if raw_data.len() > u16::MAX as usize - 8 {
                log.push(format!(
                    "photon quantum v3: rejecting AddPlayer from actor {sender} slot={player_slot} (data too large: {} bytes)",
                    raw_data.len()
                ));
                out.push(OutEvent {
                    to: sender,
                    code: PROTOCOL_EVENT,
                    reliable: true,
                    payload: encode_add_player_failed(player_slot, "Player data too large"),
                });
                return true;
            }
            let existing_idx = self
                .v3_slots
                .iter()
                .position(|s| *s == Some((sender, player_slot)));
            let assigned_idx =
                existing_idx.or_else(|| self.v3_slots.iter().position(Option::is_none));
            let Some(player_idx) = assigned_idx else {
                log.push(format!(
                    "photon quantum v3: rejecting AddPlayer from actor {sender} slot={player_slot} (room full)"
                ));
                out.push(OutEvent {
                    to: sender,
                    code: PROTOCOL_EVENT,
                    reliable: true,
                    payload: encode_add_player_failed(player_slot, "Room is full"),
                });
                return true;
            };
            if self
                .v3_pending_rpcs
                .get(&(player_idx as i32))
                .is_some_and(|q| q.len() >= MAX_PENDING_RPCS_PER_SLOT)
            {
                log.push(format!(
                    "photon quantum v3: rejecting AddPlayer from actor {sender} slot={player_slot} (RPC queue full)"
                ));
                out.push(OutEvent {
                    to: sender,
                    code: PROTOCOL_EVENT,
                    reliable: true,
                    payload: encode_add_player_failed(player_slot, "Server busy"),
                });
                return true;
            }
            self.v3_slots[player_idx] = Some((sender, player_slot));
            if let Some(peer) = self.peers.get_mut(&sender)
                && !peer.slots.contains(&(player_idx as i32))
            {
                peer.slots.push(player_idx as i32);
            }
            let mut rpc = Vec::with_capacity(8 + raw_data.len());
            rpc.extend_from_slice(&sender.to_le_bytes());
            rpc.extend_from_slice(&player_slot.to_le_bytes());
            rpc.extend_from_slice(&raw_data);
            self.v3_pending_rpcs
                .entry(player_idx as i32)
                .or_default()
                .push_back((rpc, false));
            log.push(format!(
                "photon quantum v3: AddPlayer from actor {sender} slot={player_slot} -> player_idx={player_idx} ({} bytes)",
                raw_data.len()
            ));
        } else {
            if !(0..MAX_SLOTS as i32).contains(&index) {
                return true;
            }
            if !self
                .peers
                .get(&sender)
                .is_some_and(|p| p.slots.contains(&index))
            {
                return true;
            }
            log.push(format!(
                "photon quantum: SetPlayerData from actor {sender} index={index} ({} bytes)",
                data.as_ref().map_or(0, Vec::len)
            ));
            self.player_data.insert(index, data.clone());
            let payload = encode_set_player_data(index, data.as_deref());
            for &actor in self.peers.keys() {
                out.push(OutEvent {
                    to: actor,
                    code: event_code,
                    reliable: true,
                    payload: payload.clone(),
                });
            }
        }
        true
    }

    fn on_remove_player(
        &mut self,
        sender: i32,
        r: &mut BitReader<'_>,
        log: &mut Vec<String>,
        out: &mut Out,
    ) -> bool {
        let Some(player_slot) = r.read_i32() else {
            return false;
        };
        if let Some(player_idx) = self
            .v3_slots
            .iter()
            .position(|s| *s == Some((sender, player_slot)))
        {
            self.v3_slots[player_idx] = None;
            let idx_i32 = player_idx as i32;
            if let Some(peer) = self.peers.get_mut(&sender) {
                peer.slots.retain(|&s| s != idx_i32);
            }
            self.last_repeatable.remove(&idx_i32);
            self.v3_pending_rpcs.remove(&idx_i32);
            for map in self.pending_inputs.values_mut() {
                map.remove(&idx_i32);
            }
            log.push(format!(
                "photon quantum v3: RemovePlayer from actor {sender} slot={player_slot} (player_idx={player_idx})"
            ));
        } else {
            out.push(OutEvent {
                to: sender,
                code: PROTOCOL_EVENT,
                reliable: true,
                payload: encode_remove_player_failed(player_slot, "Player slot not found"),
            });
        }
        true
    }

    fn on_command(&mut self, sender: i32, r: &mut BitReader<'_>) -> bool {
        let Some(player_slot) = r.read_i32() else {
            return false;
        };
        let Some(_predicted_tick) = r.read_i32() else {
            return false;
        };
        let Some(data) = r.read_bytes() else {
            return false;
        };
        if let Some(player_idx) = self
            .v3_slots
            .iter()
            .position(|s| *s == Some((sender, player_slot)))
            && let Some(bytes) = data
        {
            let queue = self.v3_pending_rpcs.entry(player_idx as i32).or_default();
            if queue.len() < MAX_PENDING_RPCS_PER_SLOT {
                queue.push_back((bytes, true));
            }
        }
        true
    }

    fn on_tick_checksum(
        &mut self,
        sender: i32,
        r: &mut BitReader<'_>,
        log: &mut Vec<String>,
    ) -> bool {
        let Some(tick) = r.read_i32() else {
            return false;
        };
        let Some(checksum) = r.read_u64() else {
            return false;
        };
        let entry = self.checksums.entry(tick).or_default();
        for (&other_actor, &other_sum) in entry.iter() {
            if other_actor != sender && other_sum != checksum {
                log.push(format!(
                    "photon quantum: checksum mismatch at tick {tick}: actor {sender}=0x{checksum:016x} vs actor {other_actor}=0x{other_sum:016x}"
                ));
            }
        }
        entry.insert(sender, checksum);
        while self.checksums.len() > 64 {
            if let Some((&oldest, _)) = self.checksums.iter().next() {
                self.checksums.remove(&oldest);
            } else {
                break;
            }
        }
        true
    }

    fn on_frame_snapshot(&mut self, sender: i32, r: &mut BitReader<'_>, out: &mut Out) -> bool {
        let Some(tick) = r.read_i32() else {
            return false;
        };
        let Some(total_size) = r.read_i32() else {
            return false;
        };
        let Some(last) = r.read_bool() else {
            return false;
        };
        let Some(data) = r.read_bytes() else {
            return false;
        };
        if !self.peers.contains_key(&sender) {
            return true;
        }
        let payload = encode_frame_snapshot(tick, total_size, last, data.as_deref());
        if self.mode == ProtocolMode::V3 {
            let waiting: Vec<i32> = self
                .peers
                .iter()
                .filter(|&(&a, p)| a != sender && p.waiting_for_snapshot)
                .map(|(&a, _)| a)
                .collect();
            let targets: Vec<i32> = if waiting.is_empty() {
                self.peers
                    .keys()
                    .copied()
                    .filter(|&a| a != sender)
                    .collect()
            } else {
                let matched: Vec<i32> = waiting
                    .into_iter()
                    .filter(|a| {
                        self.peers
                            .get(a)
                            .is_some_and(|p| p.snapshot_source == Some(sender))
                    })
                    .collect();
                if matched.is_empty() {
                    return true;
                }
                matched
            };
            for actor in targets {
                out.push(OutEvent {
                    to: actor,
                    code: PROTOCOL_EVENT,
                    reliable: true,
                    payload: payload.clone(),
                });
                if last && let Some(p) = self.peers.get_mut(&actor) {
                    p.waiting_for_snapshot = false;
                    p.snapshot_source = None;
                    // Replay any verified ticks already emitted after the snapshot
                    // tick so the late joiner's decoder has a contiguous stream.
                    for (hist_tick, hist_payload) in &self.v3_tick_history {
                        if *hist_tick > tick {
                            out.push(OutEvent {
                                to: actor,
                                code: INPUT_EVENT,
                                reliable: true,
                                payload: hist_payload.clone(),
                            });
                        }
                    }
                }
            }
        } else {
            for &actor in self.peers.keys() {
                if actor != sender {
                    out.push(OutEvent {
                        to: actor,
                        code: PROTOCOL_EVENT,
                        reliable: true,
                        payload: payload.clone(),
                    });
                }
            }
        }
        true
    }
}
