use super::conn::*;
use super::*;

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
        let raw = self.conns[&actor].raw_player();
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
                w[word::ID] = id as i32;
                w[word::TYPE] = ty;
                w[word::NESTING_ROOT] = root;
                w[word::NESTING_KEY] = key;
                if let Some(g) = guid {
                    for (i, &chunk) in g.as_chunks::<4>().0.iter().enumerate() {
                        if let Some(slot) = w.get_mut(word::SCENE_GUID + i) {
                            *slot = i32::from_le_bytes(chunk);
                        }
                    }
                }
                w[word::WORD_COUNT] = count as i32;
                w[word::TRANSFORM_OFFSET] = transform;
                w[word::FLAGS] = fl;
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
        for t in ticks {
            if t > 0 && (t > c.input_tick || c.input_tick.saturating_sub(t) > 8) {
                c.input_tick = t;
                let due = started as f64 + f64::from(t - 1) * tick_ms;
                c.input_offset.add((due - now as f64) / 1000.0);
            }
        }
        if let Some(last) = c.last_packet_ms {
            let dt = now - last;
            if (10..=500).contains(&dt) {
                c.packet_interval.add(dt as f64 / 1000.0);
            }
        }
        if c.last_packet_ms.is_none_or(|l| now - l >= 10) {
            c.last_packet_ms = Some(now);
        }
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
        for a in targets {
            let mut f = m.clone();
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
        let raw = self.conns[&actor].raw_player();
        let player = self.conns[&actor].player;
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
                let body = &m.data[4.min(m.data.len())..];
                let words: Vec<i32> = body
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| i32::from_le_bytes(*b))
                    .collect();
                if words.len() < word::HEADER || words[word::WORD_COUNT] as usize != words.len() {
                    return;
                }
                let id = words[word::ID] as u32;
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
        let mut evicted = Vec::new();
        while c.window.len() > 1024 {
            if let Some(e) = c.window.pop_front() {
                evicted.push(e);
            }
        }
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
        for i in 0..32 {
            let changed = globals[i] != c.acked_globals[i];
            w.bool(changed);
            if changed {
                w.varlen(globals[i] as u32 as u64, 8);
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
        let cursor = c.object_cursor.max(INTERNAL_STATE);
        let reserved = self.objects.range(..=INTERNAL_STATE);
        let tail = self.objects.range((
            std::ops::Bound::Excluded(cursor),
            std::ops::Bound::Unbounded,
        ));
        let head = (cursor > INTERNAL_STATE).then(|| {
            self.objects.range((
                std::ops::Bound::Excluded(INTERNAL_STATE),
                std::ops::Bound::Included(cursor),
            ))
        });
        let mut hit_budget = false;
        let mut last_dynamic = c.object_cursor;
        for (id, o) in reserved.chain(tail).chain(head.into_iter().flatten()) {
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
                w.varlen(ow[word::TYPE] as u32 as u64, 8);
                w.varlen(ow[word::WORD_COUNT] as u32 as u64, 8);
                w.varlen(ow[word::TRANSFORM_OFFSET] as u32 as u64, 8);
                w.varlen(ow[word::FLAGS] as u32 as u64, 8);
                w.bool(ow[word::NESTING_ROOT] != 0);
                if ow[word::NESTING_ROOT] != 0 {
                    w.varlen(ow[word::NESTING_ROOT] as u32 as u64, 8);
                    w.varlen(ow[word::NESTING_KEY] as u32 as u64, 8);
                }
                let guid = &ow[word::SCENE_GUID..word::SCENE_GUID + 4];
                w.bool(guid.iter().any(|v| *v != 0));
                if guid.iter().any(|v| *v != 0) {
                    let b: Vec<u8> = guid.iter().flat_map(|v| v.to_le_bytes()).collect();
                    w.aligned(&b);
                }
                if o.changed[word::FIRST_DELTA..].iter().any(|t| *t > since) {
                    since = 0;
                }
            }
            let mut prev = word::FIRST_DELTA;
            let mut wrote = false;
            for i in word::FIRST_DELTA..o.words.len() {
                if o.changed[i] > since {
                    if owner
                        && !s.create_unconfirmed
                        && i != word::STATE_AUTHORITY
                        && (i < word::HEADER || o.changed[i] > o.authority_tick)
                    {
                        continue;
                    }
                    w.bool(true);
                    w.varlen((i - prev) as u64, 4);
                    w.varlen(zigzag(i64::from(o.words[i])), 6);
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
        while let Some(m) = c.out.front() {
            let mut probe = BitWriter::default();
            m.write(&mut probe);
            if !messages.is_empty() && w.bit_len() + probe.bit_len() > count_at + MESSAGE_BITS {
                break;
            }
            let Some(m) = c.out.pop_front() else { break };
            m.write(&mut w);
            messages.push(m);
        }
        let n = messages.len() as u16;
        w.data[count_at / 8] = n as u8;
        w.data[count_at / 8 + 1] = (n >> 8) as u8;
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
    let mut keep = BitWriter::default();
    let mut r = BitReader::new(&w.data);
    let mut left = at.min(w.bit_len());
    while left > 0 {
        let n = left.min(64);
        let Some(v) = r.bits(n) else {
            break;
        };
        keep.bits(v, n);
        left -= n;
    }
    *w = keep;
}

/// Accepted (NetCommandAccepted, 32 bytes with its padding).
pub(in crate::photon) fn accepted(local: u64, remote: u64, counter: u32) -> Vec<u8> {
    let mut b = vec![0u8; 32];
    b[0] = packet::COMMAND;
    b[1] = packet::ACCEPTED;
    b[8..16].copy_from_slice(&local.to_le_bytes());
    b[16..24].copy_from_slice(&remote.to_le_bytes());
    b[24..28].copy_from_slice(&counter.to_le_bytes());
    b
}

/// A notify packet as sent: whole, or in MTU-sized fragments; none if it would take
/// more than `FRAGMENTS_MAX`.
pub(super) fn fragments(p: &[u8]) -> Vec<Vec<u8>> {
    if p.len() <= packet::MTU {
        return vec![p.to_vec()];
    }
    let body = &p[packet::HEADER..];
    let chunks: Vec<&[u8]> = body.chunks(packet::MTU - packet::HEADER).collect();
    let n = chunks.len();
    if n > FRAGMENTS_MAX {
        return Vec::new();
    }
    chunks
        .into_iter()
        .enumerate()
        .map(|(i, c)| {
            let mut f = p[..packet::HEADER].to_vec();
            f[1] = (i + 1) as u8 | if i + 1 == n { 0x80 } else { 0 };
            f.extend_from_slice(c);
            f
        })
        .collect()
}
