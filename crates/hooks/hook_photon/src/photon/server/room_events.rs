use super::*;

impl Server {
    /// Luxon `GameServer::handle_raise_event` and its event-cache rules.
    pub(super) fn on_raise_event(
        &mut self,
        id: u64,
        req: Request,
        channel: u8,
        reliable: bool,
        now: i64,
    ) {
        let Some((gk, me)) = self
            .conns
            .get(&id)
            .map(|c| (c.game.clone(), if c.left { 0 } else { c.actor }))
        else {
            return;
        };
        let Some(gk) = gk.filter(|_| me != 0) else {
            return;
        };
        let code = param(&req.params, key::CODE)
            .and_then(Value::as_u8)
            .unwrap_or(0);
        let fusion = code == super::super::fusion::RELAY_EVENT
            || code == super::super::fusion::PROTOCOL_EVENT;
        if trace() || (fusion && fusion_trace()) {
            let to = param(&req.params, key::ACTOR_LIST).and_then(Value::as_ints);
            let data = match param(&req.params, key::DATA) {
                Some(Value::Bytes(b)) => head(b),
                Some(v) => format!("{v:?}").chars().take(160).collect(),
                None => "-".into(),
            };
            self.log(&format!(
                "photon-trace event {code} from {me} to {to:?}: {data}"
            ));
        }
        if code > 220 {
            if channel == 0 {
                self.gs_fail(
                    id,
                    op::RAISE_EVENT,
                    err::OPERATION_INVALID,
                    "Event codes above 220 are reserved",
                );
            }
            return;
        }
        let data_ref = param(&req.params, key::DATA).filter(|d| !d.is_null());
        let cache_op = param(&req.params, key::CACHE)
            .and_then(Value::as_u8)
            .unwrap_or(0);
        let mut targets = param(&req.params, key::ACTOR_LIST).and_then(Value::as_ints);
        let group = param(&req.params, key::GROUP)
            .and_then(Value::as_u8)
            .unwrap_or(0);
        let receivers = param(&req.params, key::RECEIVER_GROUP)
            .and_then(Value::as_u8)
            .unwrap_or(0);
        if self.route_quantum_event(&gk, me, code, data_ref, &mut targets, now) {
            return;
        }
        if self.route_fusion_relay(&gk, me, code, data_ref, &mut targets, now) {
            return;
        }
        if self.route_fusion_protocol(&gk, me, code, data_ref, &mut targets) {
            return;
        }
        let data = data_ref.cloned();
        let Some(g) = self.games.get_mut(&gk) else {
            return;
        };
        if apply_event_cache(
            g,
            EventCacheArgs {
                cache_op,
                code,
                me,
                group,
                receivers,
                channel,
                params: &req.params,
                targets: &targets,
                data: &data,
            },
        ) {
            return;
        }
        let mut params = Vec::with_capacity(if data.is_some() { 2 } else { 1 });
        params.push((key::ACTOR_NR, Value::Int(me)));
        if let Some(d) = data {
            params.push((key::DATA, d));
        }
        let rcv = match (targets, receivers) {
            (Some(t), _) => Receivers::Actors(t),
            (None, 1) => Receivers::All,
            (None, 2) => Receivers::Master,
            _ => Receivers::Others,
        };
        let e = EventMsg { code, params };
        if group != 0 {
            let in_group: Vec<i32> = g
                .actors
                .iter()
                .filter(|a| {
                    a.in_group(group)
                        && match &rcv {
                            Receivers::All => true,
                            Receivers::Others => a.nr != me,
                            Receivers::Master => a.nr == g.master,
                            Receivers::Actors(l) => l.contains(&a.nr),
                        }
                })
                .map(|a| a.nr)
                .collect();
            return self.deliver(&gk, me, Receivers::Actors(in_group), &e, channel, reliable);
        }
        self.deliver(&gk, me, rcv, &e, channel, reliable);
    }

    /// Photon Quantum deterministic plugin (actor 0): protocol (100), simulation (101),
    /// and input (102/103) events. Returns `true` when the event was fully consumed.
    fn route_quantum_event(
        &mut self,
        gk: &GameKey,
        me: i32,
        code: u8,
        data: Option<&Value>,
        targets: &mut Option<Vec<i32>>,
        now: i64,
    ) -> bool {
        if !(super::super::quantum::PROTOCOL_EVENT..=super::super::quantum::VERIFIED_INPUT_EVENT)
            .contains(&code)
        {
            return false;
        }
        let targets_zero = targets.as_ref().is_some_and(|t| t.contains(&0));
        let mut quantum_handled = false;
        let mut quantum_out = Vec::new();
        let mut quantum_lines = Vec::new();
        if let (Some(g), Some(Value::Bytes(bytes))) = (self.games.get_mut(gk), data) {
            if g.quantum.is_none()
                && g.fusion.is_none()
                && code == super::super::quantum::PROTOCOL_EVENT
                && targets_zero
            {
                match super::super::quantum::probe_event_100(bytes) {
                    super::super::quantum::Probe::SupportedJoin { version } => {
                        quantum_lines.push(format!(
                            "photon: auto-attached Quantum deterministic plugin to room '{}' (protocol {version})",
                            gk.1
                        ));
                        g.quantum = Some(super::super::quantum::Plugin::new());
                    }
                    super::super::quantum::Probe::UnsupportedVersion { version } => {
                        quantum_lines.push(format!(
                            "gap: photon room '{}' got Photon Quantum protocol event {code} (version '{version}', only 1.2.x and 3.x are currently implemented; {})",
                            gk.1,
                            head(bytes)
                        ));
                        quantum_handled = true;
                    }
                    super::super::quantum::Probe::NotQuantum => {}
                }
            }
            if targets_zero && let Some(plugin) = g.quantum.as_mut() {
                quantum_out = plugin.handle(me, code, bytes, now, &mut quantum_lines);
                quantum_handled = true;
            }
        }
        for l in quantum_lines {
            self.log(&l);
        }
        if !quantum_out.is_empty() {
            self.send_quantum(gk, quantum_out);
        }
        quantum_handled && strip_plugin_target(targets)
    }

    /// Fusion Shared mode: relayed connection packets to the plugin (actor 0) go to
    /// PeerParty's Shared server. Returns `true` when the event was fully consumed.
    fn route_fusion_relay(
        &mut self,
        gk: &GameKey,
        me: i32,
        code: u8,
        data: Option<&Value>,
        targets: &mut Option<Vec<i32>>,
        now: i64,
    ) -> bool {
        if code != super::super::fusion::RELAY_EVENT
            || !targets.as_ref().is_some_and(|t| t.contains(&0))
        {
            return false;
        }
        let Some(g) = self.games.get_mut(gk) else {
            return true;
        };
        let (players, master) = (g.max_players.max(0) as usize, g.master);
        if let (Some(plugin), Some(Value::Bytes(bytes))) = (g.fusion.as_mut(), data) {
            let mut lines = Vec::new();
            let out = plugin.relay(me, bytes, now, players, master, &mut lines);
            for l in lines {
                self.log(&l);
            }
            self.send_relay(gk, out);
            return strip_plugin_target(targets);
        }
        if g.fusion.is_none() {
            let payload = match data {
                Some(Value::Bytes(b)) => head(b),
                Some(v) => format!("{v:?}").chars().take(120).collect(),
                None => "none".into(),
            };
            self.log(&format!(
                "gap: photon room '{}' got Fusion relay event {code} for actor 0 from actor {me} with no Fusion plugin attached ({payload})",
                gk.1
            ));
        }
        false
    }

    /// Fusion's protocol messages to its plugin (actor 0). Returns `true` when consumed.
    fn route_fusion_protocol(
        &mut self,
        gk: &GameKey,
        me: i32,
        code: u8,
        data: Option<&Value>,
        targets: &mut Option<Vec<i32>>,
    ) -> bool {
        if code != super::super::fusion::PROTOCOL_EVENT
            || !targets.as_ref().is_some_and(|t| t.contains(&0))
        {
            return false;
        }
        let Some(g) = self.games.get_mut(gk) else {
            return true;
        };
        if let (Some(plugin), Some(Value::Bytes(bytes))) = (g.fusion.as_mut(), data) {
            let mut lines = Vec::new();
            let unique = || {
                let mut id = [0u8; 8];
                let bytes = random_bytes(id.len());
                for (dst, src) in id.iter_mut().zip(bytes.iter()) {
                    *dst = *src;
                }
                id[7] |= 1;
                id
            };
            let out = plugin.handle(me, bytes, unique, &mut lines);
            let master_request = plugin.take_master_request();
            for l in lines {
                self.log(&l);
            }
            self.send_fusion_protocol(gk, out);
            if let Some(nr) = master_request {
                self.set_master(gk, nr);
            }
            return strip_plugin_target(targets);
        }
        if g.fusion.is_none() {
            let payload = match data {
                Some(Value::Bytes(b)) => head(b),
                Some(v) => format!("{v:?}").chars().take(120).collect(),
                None => "none".into(),
            };
            self.log(&format!(
                "gap: photon room '{}' got Fusion protocol event {code} for actor 0 from actor {me} with no Fusion plugin attached ({payload})",
                gk.1
            ));
        }
        false
    }
}

fn strip_plugin_target(targets: &mut Option<Vec<i32>>) -> bool {
    let Some(t) = targets.as_mut() else {
        return true;
    };
    t.retain(|a| *a != 0);
    if t.is_empty() {
        *targets = None;
        return true;
    }
    false
}

struct EventCacheArgs<'a> {
    cache_op: u8,
    code: u8,
    me: i32,
    group: u8,
    receivers: u8,
    channel: u8,
    params: &'a Params,
    targets: &'a Option<Vec<i32>>,
    data: &'a Option<Value>,
}

/// Applies Photon event-cache operations. Returns `true` when the caller should skip broadcast.
fn apply_event_cache(g: &mut Game, args: EventCacheArgs<'_>) -> bool {
    let EventCacheArgs {
        cache_op,
        code,
        me,
        group,
        receivers,
        channel,
        params,
        targets,
        data,
    } = args;
    match cache_op {
        1 if targets.is_none() && receivers != 2 => {
            // Legacy PUN Classic MergeCache: merge into existing (code, sender == me)
            // entry if present (merging Hashtables when both are Hashtables), else add.
            let total_bytes: usize = g.cache.iter().map(|e| e.weight).sum();
            if let Some(entry) = g
                .cache
                .iter_mut()
                .find(|e| e.code == code && e.sender == me && e.group == group)
            {
                let delete_null = g.flags & flag::DELETE_NULL_PROPS != 0;
                let old_weight = entry.weight;
                let merged = match (&entry.data, data) {
                    (Some(Value::Hashtable(existing)), Some(Value::Hashtable(incoming))) => {
                        let mut table = existing.clone();
                        for (k, v) in incoming {
                            if v.is_null() && delete_null {
                                table_remove(&mut table, k);
                            } else {
                                table_set(&mut table, k.clone(), v.clone());
                            }
                        }
                        Some(Value::Hashtable(table))
                    }
                    _ => data.clone(),
                };
                let new_weight = merged.as_ref().map_or(0, Value::weight);
                if total_bytes
                    .saturating_sub(old_weight)
                    .saturating_add(new_weight)
                    <= CACHE_BYTES
                {
                    entry.data = merged;
                    entry.weight = new_weight;
                    entry.channel = channel;
                    entry.reliable = true;
                }
            } else {
                let weight = data.as_ref().map_or(0, Value::weight);
                if g.cache.len() < CACHE_EVENTS && total_bytes.saturating_add(weight) <= CACHE_BYTES
                {
                    let slice = param(params, key::CACHE_SLICE_INDEX)
                        .and_then(Value::as_i32)
                        .unwrap_or(g.cache_slice);
                    g.cache.push(Cached {
                        code,
                        sender: me,
                        data: data.clone(),
                        weight,
                        channel,
                        reliable: true,
                        slice,
                        group,
                    });
                }
            }
        }
        2 if targets.is_none() && receivers != 2 => {
            // Legacy PUN Classic ReplaceCache: replace all (code, sender == me, group) entries.
            g.cache
                .retain(|e| !(e.code == code && e.sender == me && e.group == group));
            let weight = data.as_ref().map_or(0, Value::weight);
            if g.cache.len() < CACHE_EVENTS
                && g.cache
                    .iter()
                    .map(|e| e.weight)
                    .sum::<usize>()
                    .saturating_add(weight)
                    <= CACHE_BYTES
            {
                let slice = param(params, key::CACHE_SLICE_INDEX)
                    .and_then(Value::as_i32)
                    .unwrap_or(g.cache_slice);
                g.cache.push(Cached {
                    code,
                    sender: me,
                    data: data.clone(),
                    weight,
                    channel,
                    reliable: true,
                    slice,
                    group,
                });
            }
        }
        3 => {
            // Legacy PUN Classic RemoveCache: remove cached events by (code, sender == me, group);
            // code 0 matches any event code from this sender in that group. Does not broadcast.
            g.cache
                .retain(|e| !(e.sender == me && e.group == group && (code == 0 || e.code == code)));
            return true;
        }
        6 => {
            // RemoveFromRoomCache: by code (0 = any), sender list and data subset.
            g.cache.retain(|e| {
                let code_hit = code == 0 || e.code == code;
                let sender_hit = targets.as_ref().is_none_or(|t| t.contains(&e.sender));
                let data_hit = match (data, &e.data) {
                    (None, _) => true,
                    (Some(Value::Hashtable(want)), Some(Value::Hashtable(have))) => want
                        .iter()
                        .all(|(k, v)| table_get(have, k).is_some_and(|h| same(h, v))),
                    (Some(want), Some(have)) => same(want, have),
                    (Some(_), None) => false,
                };
                !(code_hit && sender_hit && data_hit)
            });
            return true;
        }
        7 => {
            let ids = g.actor_ids();
            g.cache.retain(|e| e.sender == 0 || ids.contains(&e.sender));
            return true;
        }
        10 => {
            // SliceIncreaseIndex.
            g.cache_slice = g.cache_slice.saturating_add(1);
            return true;
        }
        11 => {
            // SliceSetIndex.
            if let Some(idx) = param(params, key::CACHE_SLICE_INDEX).and_then(Value::as_i32) {
                g.cache_slice = idx;
            }
            return true;
        }
        12 => {
            // SlicePurgeIndex.
            let idx = param(params, key::CACHE_SLICE_INDEX)
                .and_then(Value::as_i32)
                .unwrap_or(g.cache_slice);
            g.cache.retain(|e| e.slice != idx);
            return true;
        }
        13 => {
            // SlicePurgeUpToIndex.
            let idx = param(params, key::CACHE_SLICE_INDEX)
                .and_then(Value::as_i32)
                .unwrap_or(g.cache_slice);
            g.cache.retain(|e| e.slice > idx);
            return true;
        }
        4 | 5 if targets.is_none() && receivers != 2 => {
            // Past the limits the event still goes to who is here, and isn't kept
            // for who comes later.
            let weight = data.as_ref().map_or(0, Value::weight);
            if g.cache.len() < CACHE_EVENTS
                && g.cache
                    .iter()
                    .map(|e| e.weight)
                    .sum::<usize>()
                    .saturating_add(weight)
                    <= CACHE_BYTES
            {
                let slice = param(params, key::CACHE_SLICE_INDEX)
                    .and_then(Value::as_i32)
                    .unwrap_or(g.cache_slice);
                g.cache.push(Cached {
                    code,
                    sender: if cache_op == 5 { 0 } else { me },
                    data: data.clone(),
                    weight,
                    channel,
                    reliable: true,
                    slice,
                    group,
                });
            }
        }
        _ => {}
    }
    false
}
