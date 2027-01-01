use super::conn::*;
use super::*;

pub(super) fn drain_window_overflow(
    window: &mut std::collections::VecDeque<Envelope>,
) -> Vec<Envelope> {
    let mut evicted = Vec::new();
    while window.len() > 1024 {
        if let Some(e) = window.pop_front() {
            evicted.push(e);
        }
    }
    evicted
}

impl Server {
    // -------------------------------------------------------------- what clients send

    pub(super) fn body(&mut self, actor: i32, body: &[u8], now: i64, master: i32, out: &mut Out) {
        if self.v2.is_some() {
            self.body_v2(actor, body, now, master, out);
            return;
        }
        let mut r = BitReader::new(body);
        let Some(has_state) = r.bool() else { return };
        if has_state && self.state(actor, &mut r, now).is_none() {
            self.log.push(format!(
                "photon: Fusion Shared packet from actor {actor} didn't parse"
            ));
            return;
        }
        r.align();
        let Some(count) = r.u16() else { return };
        let mut got = Vec::new();
        for _ in 0..count {
            match Message::read(&mut r) {
                Some(m) => got.push(m),
                None => return,
            }
        }
        for m in got {
            self.incoming(actor, m, master, out);
        }
    }

    pub(super) fn state(&mut self, actor: i32, r: &mut BitReader, now: i64) -> Option<()> {
        // Inputs: the ticks the client simulated.
        let n = r.u32()? as i32;
        if !(0..=1024).contains(&n) {
            return None;
        }
        let mut ticks = Vec::new();
        for _ in 0..n {
            ticks.push(r.varlen(8)? as i32);
        }
        let aoi = r.u8()?;
        for _ in 0..aoi {
            r.skip(32 * 5)?;
        }
        let raw = self.conns.get(&actor)?.raw_player();
        // Destroys.
        let mut destroys = Vec::new();
        if r.bool()? {
            let n = r.varlen(8)?;
            if n > 4096 {
                return None;
            }
            for _ in 0..n {
                destroys.push(r.varlen(8)? as u32);
            }
        }
        // Objects the client has state authority over.
        let tick = self.core.tick + 1;
        while r.bool()? {
            let id = r.varlen(8)? as u32;
            let mut create = None;
            if r.bool()? {
                let ty = r.varlen(8)? as i32;
                let count = r.varlen(8)? as usize;
                let transform = r.varlen(8)? as i32;
                let fl = r.varlen(8)? as i32;
                let (root, key) = if r.bool()? {
                    (r.varlen(8)? as i32, r.varlen(8)? as i32)
                } else {
                    (0, 0)
                };
                let guid = if r.bool()? {
                    Some(r.aligned(16)?)
                } else {
                    None
                };
                create = Some((ty, count, transform, fl, root, key, guid));
            }
            let mut words = Vec::new();
            let mut at = word::FIRST_DELTA;
            while r.bool()? {
                // A step that wraps would land back in the header words (or panic): the
                // packet is malformed.
                at = at.checked_add(usize::try_from(r.varlen(4)?).ok()?)?;
                words.push((at, unzigzag(r.varlen(6)?) as i32));
            }
            if id == INTERNAL_STATE {
                continue;
            }
            if !self.objects.contains_key(&id) {
                let Some((ty, count, transform, fl, root, key, guid)) = create else {
                    continue;
                };
                // The client says how big its object is, and each word is kept twice (its
                // value and when it changed): a short packet naming many objects of the
                // biggest size took hundreds of megabytes.
                if !self.room_for(count) {
                    continue;
                }
                let mut w = vec![0; count];
                let set = |w: &mut [i32], idx: usize, val: i32| {
                    if let Some(slot) = w.get_mut(idx) {
                        *slot = val;
                    }
                };
                set(&mut w, word::ID, id as i32);
                set(&mut w, word::TYPE, ty);
                set(&mut w, word::NESTING_ROOT, root);
                set(&mut w, word::NESTING_KEY, key);
                if let Some(g) = guid {
                    for (i, &chunk) in g.as_chunks::<4>().0.iter().enumerate() {
                        set(&mut w, word::SCENE_GUID + i, i32::from_le_bytes(chunk));
                    }
                }
                set(&mut w, word::WORD_COUNT, count as i32);
                set(&mut w, word::TRANSFORM_OFFSET, transform);
                set(&mut w, word::FLAGS, fl);
                let mut o = Object::new(w);
                // The creator holds state authority until it says otherwise.
                o.set_authority(raw, tick);
                self.objects.insert(id, o);
                if let Some(c) = self.conns.get_mut(&actor) {
                    c.objects.insert(
                        id,
                        Sent {
                            tick,
                            create_unconfirmed: false,
                            create_in_flight: false,
                        },
                    );
                }
            }
            let Some(o) = self.objects.get_mut(&id) else {
                continue;
            };
            if o.authority() != raw {
                continue;
            }
            for (i, v) in words {
                if i != word::STATE_AUTHORITY {
                    o.set(i, v, tick);
                }
            }
        }
        for id in destroys {
            // The room's own state object is the server's: no player destroys it.
            if id != INTERNAL_STATE
                && self
                    .objects
                    .get(&id)
                    .is_some_and(|o| o.authority() == raw || o.authority() == 0)
            {
                self.destroy(id, Some(actor));
            }
        }
        // Timing feedback.
        let started = self.core.started_ms.unwrap_or(now);
        let tick_ms = self.tick_ms();
        let c = self.conns.get_mut(&actor)?;
        record_packet_timing(
            &mut c.input_tick,
            &mut c.input_offset,
            &mut c.packet_interval,
            &mut c.last_packet_ms,
            ticks.into_iter().filter(|&t| t > 0),
            PacketClock {
                started_ms: started,
                tick_ms,
                now,
            },
        );
        Some(())
    }

    pub(super) fn incoming(&mut self, actor: i32, mut m: Message, master: i32, out: &mut Out) {
        let Some(c) = self.conns.get_mut(&actor) else {
            return;
        };
        m.source = c.raw_player();
        if m.flags & msg::UNRELIABLE != 0 {
            self.route(actor, m, master, out);
            return;
        }
        if m.seq <= c.in_seq || m.seq > c.in_seq + AHEAD_MAX {
            return;
        }
        c.in_waiting.insert(m.seq, m);
        let mut ready = Vec::new();
        while let Some(m) = c.in_waiting.remove(&(c.in_seq + 1)) {
            c.in_seq += 1;
            ready.push(m);
        }
        for m in ready {
            self.route(actor, m, master, out);
        }
    }

    pub(super) fn route(&mut self, actor: i32, m: Message, master: i32, _out: &mut Out) {
        if let Some(kind) = m.internal_kind() {
            if m.flags & msg::TARGET_SERVER != 0 {
                self.internal(actor, kind, &m, master);
            }
            return;
        }
        if m.flags & msg::TARGET_SERVER != 0 {
            return;
        }
        let roundtrip = m.flags & msg::ALLOW_ROUNDTRIP != 0;
        let to = if m.flags & msg::TARGET_PLAYER != 0 {
            match m.target {
                -1 => {
                    let r = if self.v2.is_some() {
                        self.master_raw()
                    } else {
                        self.core.resolve_master_raw(
                            0,
                            self.conns.get(&master).map(Conn::raw_player),
                            self.conns.values().map(Conn::raw_player),
                        )
                    };
                    if r > 0 { Some(r) } else { return }
                }
                t if t > 0 => Some(t),
                _ => return,
            }
        } else {
            None
        };
        let mut targets: Vec<i32> = self
            .conns
            .iter()
            .filter(|(a, c)| (**a != actor || roundtrip) && to.is_none_or(|t| c.raw_player() == t))
            .map(|(a, _)| *a)
            .collect();
        targets.sort();
        let mut full = Vec::new();
        let mut msg = Some(m);
        let last_idx = targets.len().saturating_sub(1);
        for (i, a) in targets.into_iter().enumerate() {
            let mut f = if i == last_idx {
                let Some(owned) = msg.take() else { break };
                owned
            } else {
                let Some(src) = msg.as_ref() else { break };
                src.clone()
            };
            if to.is_some() {
                f.target = 0;
            }
            if self.conns.get_mut(&a).is_some_and(|c| !c.queue(f)) {
                full.push(a);
            }
        }
        self.log_full(full);
    }

    pub(super) fn log_full(&mut self, actors: Vec<i32>) {
        for a in actors {
            self.log.push(format!("photon: Fusion Shared: {OUT_MAX} messages wait for actor {a}; a message to it was dropped"));
        }
    }

    pub(super) fn internal(&mut self, actor: i32, kind: i32, m: &Message, master: i32) {
        if self.v2.is_some() {
            self.internal_v2(actor, kind, m, master);
            return;
        }
        let Some((raw, player)) = self.conns.get(&actor).map(|c| (c.raw_player(), c.player)) else {
            return;
        };
        let tick = self.core.tick + 1;
        match kind {
            msg::SCENE_LOAD if actor == master || master == 0 => {
                if let Some(scene) = m.i32_at(4) {
                    self.log.push(format!(
                        "photon: Fusion Shared scene {scene} (from actor {actor})"
                    ));
                    self.globals[0] = scene;
                }
            }
            msg::SCENE_OBJECT_DATA if actor == master || master == 0 => {
                let body = m.data.get(4..).unwrap_or_default();
                let words: Vec<i32> = body
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| i32::from_le_bytes(*b))
                    .collect();
                if words.len() < word::HEADER
                    || words.get(word::WORD_COUNT).copied() != Some(words.len() as i32)
                {
                    return;
                }
                let Some(id) = words.get(word::ID).map(|&v| v as u32) else {
                    return;
                };
                if id == INTERNAL_STATE {
                    return;
                }
                if !self.objects.contains_key(&id) && !self.room_for(words.len()) {
                    return;
                }
                let o = self
                    .objects
                    .entry(id)
                    .or_insert_with(|| Object::new(vec![0; words.len()]));
                for (i, v) in words.into_iter().enumerate() {
                    if i < word::FIRST_DELTA {
                        // An object there already may be shorter than this one says.
                        if let Some(w) = o.words.get_mut(i) {
                            *w = v;
                        }
                    } else {
                        o.set(i, v, tick);
                    }
                }
            }
            msg::REQUEST_STATE_AUTHORITY => {
                let (Some(id), Some(acquire)) = (m.i32_at(4), m.i32_at(8)) else {
                    return;
                };
                let id = id as u32;
                if id == INTERNAL_STATE {
                    return;
                }
                let Some(o) = self.objects.get_mut(&id) else {
                    return;
                };
                let now = o.authority();
                if acquire != 0 {
                    if now == 0
                        || now == raw
                        || o.flags() & flags::ALLOW_STATE_AUTHORITY_OVERRIDE != 0
                    {
                        o.set_authority(raw, tick);
                    }
                } else if now == raw {
                    o.set_authority(0, tick);
                }
            }
            msg::SET_PLAYER_OBJECT => {
                if let (Some(id), Some(s)) = (m.i32_at(4), self.objects.get_mut(&INTERNAL_STATE)) {
                    s.set(word::HEADER + player, id, tick);
                }
            }
            _ => {}
        }
    }

    // -------------------------------------------------------------- what the server sends

    /// Timers: the server tick (state to everyone) and timeouts.
    pub fn tick(&mut self, now: i64) -> Out {
        let mut out = Out::new();
        let dead: Vec<i32> = self
            .conns
            .iter()
            .filter(|(_, c)| now - c.last_recv_ms > TIMEOUT_MS)
            .map(|(a, _)| *a)
            .collect();
        for a in dead {
            self.log
                .push(format!("photon: Fusion Shared actor {a} timed out"));
            out.push((
                a,
                vec![
                    packet::COMMAND,
                    packet::DISCONNECT,
                    packet::DISCONNECT_REQUESTED,
                ],
            ));
            self.left(a);
        }
        let (tick_ms, tick_step) = (self.tick_ms(), self.tick_step());
        if !self.core.advance_tick(now, tick_ms, tick_step) {
            return out;
        }
        if self.v2.is_some() {
            self.sync_master_v2();
        }
        if self.core.status_due(now) {
            let mut who: Vec<String> = self
                .conns
                .iter()
                .map(|(a, c)| format!("{} (actor {a})", c.player))
                .collect();
            who.sort();
            let scene = if self.v2.is_some() {
                self.scene_v2()
            } else {
                self.globals[0].to_string()
            };
            self.log.push(format!(
                "photon: Fusion Shared tick {}: players {}, {} objects, scene {scene}",
                self.core.tick,
                who.join(", "),
                self.objects.len(),
            ));
        }
        let actors: Vec<i32> = self.conns.keys().copied().collect();
        for a in actors {
            if self.v2.is_some() {
                self.send_state_v2(a, &mut out);
                self.send_reliable_v2(a, &mut out);
            } else {
                self.send_state(a, &mut out);
            }
        }
        out
    }

    /// Sends a notify packet's `body` to `actor`, keeping what it carried for when it's
    /// acknowledged or lost.
    /// `carried` gets its sequence here.
    pub(super) fn send_notify(
        &mut self,
        actor: i32,
        body: &[u8],
        mut carried: Envelope,
        out: &mut Out,
    ) {
        let Some(c) = self.conns.get_mut(&actor) else {
            return;
        };
        carried.messages.retain(|m| m.flags & msg::UNRELIABLE == 0);
        c.send_seq = c.send_seq.wrapping_add(1);
        let h = Notify {
            kind: packet::NOTIFY_DATA,
            fragment: 0,
            seq: c.send_seq,
            ack: c.recv_seq,
            mask: c.recv_mask,
        };
        carried.seq = c.send_seq;
        c.window.push_back(carried);
        let evicted = drain_window_overflow(&mut c.window);
        let mut bytes = h.bytes().to_vec();
        bytes.extend_from_slice(body);
        if !evicted.is_empty() {
            self.requeue_lost(actor, evicted);
        }
        let parts = fragments(&bytes);
        if parts.is_empty() {
            self.log.push(format!(
                "photon: Fusion Shared packet for actor {actor} too big to send ({} bytes)",
                bytes.len()
            ));
        }
        for p in parts {
            out.push((actor, p));
        }
    }

    pub(super) fn send_state(&mut self, actor: i32, out: &mut Out) {
        let tick = self.core.tick;
        let globals = self.globals;
        let Some(c) = self.conns.get_mut(&actor) else {
            return;
        };
        let mut w = BitWriter::default();
        w.bool(true);
        w.f64(c.input_offset.val);
        w.f64(c.input_offset.dev);
        w.f64(c.packet_interval.val);
        w.f64(c.packet_interval.dev);
        w.leb(tick as u32);
        for (&g, &ack) in globals.iter().zip(c.acked_globals.iter()) {
            let changed = g != ack;
            w.bool(changed);
            if changed {
                w.varlen(g as u32 as u64, 8);
            }
        }
        let destroys: Vec<u32> = std::mem::take(&mut c.destroys);
        w.bool(!destroys.is_empty());
        if !destroys.is_empty() {
            w.varlen(destroys.len() as u64, 8);
            for id in &destroys {
                w.varlen(u64::from(*id), 8);
            }
        }
        let raw = c.raw_player();
        let mut sent = Vec::new();
        let mut hit_budget = false;
        let mut last_dynamic = c.object_cursor;
        for (id, o) in rotating_objects(&self.objects, INTERNAL_STATE, c.object_cursor) {
            if w.bit_len() >= OBJECT_BITS {
                hit_budget = true;
                break;
            }
            let s = c.objects.entry(*id).or_insert(Sent {
                tick: 0,
                create_unconfirmed: true,
                create_in_flight: false,
            });
            if s.tick == tick || (s.create_unconfirmed && s.create_in_flight) {
                if *id > INTERNAL_STATE {
                    last_dynamic = *id;
                }
                continue;
            }
            let owner = o.authority() == raw;
            let start = w.bit_len();
            let mut since = s.tick;
            w.bool(true);
            w.varlen(u64::from(*id), 8);
            w.bool(s.create_unconfirmed);
            if s.create_unconfirmed {
                let ow = &o.words;
                let word_at = |idx: usize| ow.get(idx).copied().unwrap_or(0);
                w.varlen(word_at(word::TYPE) as u32 as u64, 8);
                w.varlen(word_at(word::WORD_COUNT) as u32 as u64, 8);
                w.varlen(word_at(word::TRANSFORM_OFFSET) as u32 as u64, 8);
                w.varlen(word_at(word::FLAGS) as u32 as u64, 8);
                let nesting_root = word_at(word::NESTING_ROOT);
                w.bool(nesting_root != 0);
                if nesting_root != 0 {
                    w.varlen(nesting_root as u32 as u64, 8);
                    w.varlen(word_at(word::NESTING_KEY) as u32 as u64, 8);
                }
                let guid = ow
                    .get(word::SCENE_GUID..word::SCENE_GUID + 4)
                    .unwrap_or_default();
                let has_guid = guid.iter().any(|v| *v != 0);
                w.bool(has_guid);
                if has_guid {
                    let mut b = [0u8; 16];
                    for (dst, v) in b.as_chunks_mut::<4>().0.iter_mut().zip(guid) {
                        *dst = v.to_le_bytes();
                    }
                    w.aligned(&b);
                }
                if o.changed
                    .get(word::FIRST_DELTA..)
                    .is_some_and(|ch| ch.iter().any(|t| *t > since))
                {
                    since = 0;
                }
            }
            let mut prev = word::FIRST_DELTA;
            let mut wrote = false;
            for (i, (&val, &ch)) in o
                .words
                .iter()
                .zip(o.changed.iter())
                .enumerate()
                .skip(word::FIRST_DELTA)
            {
                if ch > since {
                    if owner
                        && !s.create_unconfirmed
                        && i != word::STATE_AUTHORITY
                        && (i < word::HEADER || ch > o.authority_tick)
                    {
                        continue;
                    }
                    w.bool(true);
                    w.varlen((i - prev) as u64, 4);
                    w.varlen(zigzag(i64::from(val)), 6);
                    prev = i;
                    wrote = true;
                }
            }
            if !wrote || prev == word::FIRST_DELTA {
                // Nothing (Fusion drops an object whose only word is the first one too).
                truncate(&mut w, start);
                s.tick = tick;
                if *id > INTERNAL_STATE {
                    last_dynamic = *id;
                }
                continue;
            }
            w.bool(false);
            sent.push((*id, if s.create_unconfirmed { 0 } else { s.tick }));
            if s.create_unconfirmed {
                s.create_in_flight = true;
            }
            s.tick = tick;
            if *id > INTERNAL_STATE {
                last_dynamic = *id;
            }
        }
        c.object_cursor = if hit_budget { last_dynamic } else { 0 };
        w.bool(false);
        // Messages.
        w.pad();
        let count_at = w.bit_len();
        w.u16(0);
        let mut messages = Vec::new();
        let mut probe = BitWriter::default();
        while let Some(m) = c.out.front() {
            truncate(&mut probe, 0);
            m.write(&mut probe);
            if !messages.is_empty() && w.bit_len() + probe.bit_len() > count_at + MESSAGE_BITS {
                break;
            }
            let Some(m) = c.out.pop_front() else { break };
            m.write(&mut w);
            messages.push(m);
        }
        let n = messages.len() as u16;
        if let Some(dst) = w.data.get_mut(count_at / 8..count_at / 8 + 2) {
            dst.copy_from_slice(&n.to_le_bytes());
        }
        w.pad();
        self.send_notify(
            actor,
            &w.data,
            Envelope {
                seq: 0,
                objects: sent,
                destroys,
                messages,
                globals: Some(globals),
                reliable: None,
            },
            out,
        );
    }
}

/// Drops everything written after bit `at`.
pub(super) fn truncate(w: &mut BitWriter, at: usize) {
    if at >= w.bit_len() {
        return;
    }
    let bytes = at.div_ceil(8);
    w.data.truncate(bytes);
    let rem = at % 8;
    if rem != 0
        && let Some(last) = w.data.last_mut()
    {
        *last &= (1u8 << rem) - 1;
    }
    w.set_bit_len(at);
}

/// Accepted (NetCommandAccepted, 32 bytes with its padding).
pub(in crate::photon) fn accepted(local: u64, remote: u64, counter: u32) -> Vec<u8> {
    let mut b = [0u8; 32];
    b[0] = packet::COMMAND;
    b[1] = packet::ACCEPTED;
    b[8..16].copy_from_slice(&local.to_le_bytes());
    b[16..24].copy_from_slice(&remote.to_le_bytes());
    b[24..28].copy_from_slice(&counter.to_le_bytes());
    b.to_vec()
}

/// A notify packet as sent: whole, or in MTU-sized fragments; none if it would take
/// more than `FRAGMENTS_MAX`.
pub(super) fn fragments(p: &[u8]) -> Vec<Vec<u8>> {
    if p.len() <= packet::MTU {
        return vec![p.to_vec()];
    }
    let Some((header, body)) = p.split_at_checked(packet::HEADER) else {
        return Vec::new();
    };
    let chunks = body.chunks(packet::MTU - packet::HEADER);
    let n = chunks.len();
    if n > FRAGMENTS_MAX {
        return Vec::new();
    }
    chunks
        .enumerate()
        .map(|(i, c)| {
            let mut f = Vec::with_capacity(packet::HEADER + c.len());
            f.extend_from_slice(header);
            if let Some(frag) = f.get_mut(1) {
                *frag = (i + 1) as u8 | if i + 1 == n { 0x80 } else { 0 };
            }
            f.extend_from_slice(c);
            f
        })
        .collect()
}
