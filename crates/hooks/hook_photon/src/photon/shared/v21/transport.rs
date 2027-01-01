use super::super::rotating_objects;
use super::super::{Out, distance};
use super::codec::*;
use super::state::*;
use super::{MAX_RESERVED_ID, Server};

impl Server {
    // -------------------------------------------------------------- transport

    pub(super) fn transport(&mut self, actor: i32, data: &[u8], now: i64, out: &mut Out) {
        let Some(h) = Header::read(data) else { return };
        if h.kind & (wire::NOTIFY_DATA | wire::NOTIFY_ACKS) == 0 {
            self.log_unknown(actor, "unknown V2 packet kind", data);
            return;
        }
        let Some(c) = self.conns.get_mut(&actor) else {
            return;
        };
        let d = distance(h.seq, c.recv_seq);
        if d.abs() >= wire::SEQUENCE_SPAN || d == 0 || d <= -64 {
            return;
        }
        if d < 0 && (c.recv_mask & (1u64 << (-d) as u32)) != 0 {
            return;
        }
        let record_recv = |c: &mut Conn| -> bool {
            if d > 0 {
                c.recv_mask = if d >= 64 { 1 } else { (c.recv_mask << d) | 1 };
                c.recv_seq = h.seq;
                true
            } else {
                c.recv_mask |= 1u64 << (-d) as u32;
                false
            }
        };
        if data.len() == wire::HEADER {
            if record_recv(c) {
                self.acks(actor, h);
            }
            return;
        }
        if h.kind & wire::NOTIFY_DATA == 0 {
            return;
        }
        let ch = match h.channel {
            wire::GAME => 0,
            wire::STREAMING => 1,
            wire::GAME_RELIABLE => 2,
            _ => return,
        };
        let Some(body) = data.get(wire::HEADER..) else {
            return;
        };
        let Some(r) = c.recv.get_mut(ch) else {
            return;
        };
        // Already delivered: still record the packet's sequence and process its acks so a
        // retransmitting client stops resending it.
        if h.group <= r.group {
            let is_new = record_recv(c);
            c.acks_dirty = true;
            if is_new {
                self.acks(actor, h);
            }
            return;
        }
        // More than this server holds for a client: not taken (and not acknowledged: a
        // reliable one comes again).
        if h.index >= GROUP_FRAGMENTS_MAX || r.bytes + body.len() > RECV_BYTES_MAX {
            return;
        }
        let is_new = record_recv(c);
        c.acks_dirty = true;
        let Some(r) = c.recv.get_mut(ch) else {
            return;
        };
        if let std::collections::btree_map::Entry::Vacant(e) = r.queue.entry((h.group, h.index)) {
            r.bytes += body.len();
            e.insert((h.last(), body.to_vec()));
        }
        if is_new {
            self.acks(actor, h);
        }
        self.deliver(actor, ch, now, out);
    }

    /// Delivers what's complete on a channel: in group order on the reliable ones; the
    /// first complete group on Game, where an incomplete one is dropped once anything
    /// follows it.
    fn deliver(&mut self, actor: i32, ch: usize, now: i64, out: &mut Out) {
        loop {
            let Some(c) = self.conns.get_mut(&actor) else {
                return;
            };
            let Some(r) = c.recv.get_mut(ch) else {
                return;
            };
            let Some(&(head, _)) = r.queue.keys().next() else {
                return;
            };
            let target = if ch == 0 { head } else { r.group + 1 };
            let mut n = 0u32;
            let mut complete = false;
            for (&(g, i), (last, _)) in r.queue.range((target, 0)..) {
                if g != target || i != n {
                    break;
                }
                n += 1;
                if *last {
                    complete = true;
                    break;
                }
            }
            if complete {
                let mut body = Vec::new();
                for i in 0..n {
                    if let Some((_, d)) = r.queue.remove(&(target, i)) {
                        r.bytes = r.bytes.saturating_sub(d.len());
                        body.extend_from_slice(&d);
                    }
                }
                r.group = target;
                if ch == 1 {
                    self.streaming(actor, &body);
                } else {
                    self.simulation(actor, &body, now, out);
                }
                continue;
            }
            if ch != 0 || r.queue.keys().next_back().is_none_or(|&(g, _)| g <= target) {
                return;
            }
            let dropped: Vec<(u32, u32)> = r
                .queue
                .range((target, 0)..(target + 1, 0))
                .map(|(k, _)| *k)
                .collect();
            for k in dropped {
                if let Some((_, d)) = r.queue.remove(&k) {
                    r.bytes = r.bytes.saturating_sub(d.len());
                }
            }
        }
    }

    /// What a client acknowledged of what this server sent.
    fn acks(&mut self, actor: i32, h: Header) {
        let Some(c) = self.conns.get_mut(&actor) else {
            return;
        };
        let mut delivered = Vec::new();
        let mut lost = Vec::new();
        while let Some(f) = c.window.front() {
            let d = distance(f.seq, h.ack);
            if d > 0 {
                break;
            }
            let Some(f) = c.window.pop_front() else {
                break;
            };
            let ok = -d < 64 && (h.mask >> -d) & 1 != 0;
            if f.channel == wire::STREAMING {
                if !ok {
                    c.stream_resend.push_back(f.packet);
                }
                continue;
            }
            let Some(g) = c.game_groups.get_mut(&f.group) else {
                continue;
            };
            if ok {
                g.left -= 1;
                if g.left == 0
                    && let Some(removed) = c.game_groups.remove(&f.group)
                {
                    delivered.push(removed.env);
                }
            } else if let Some(removed) = c.game_groups.remove(&f.group) {
                lost.push(removed.env);
            }
        }
        for e in delivered {
            for (id, _) in e.objects {
                if let Some(s) = c.objects.get_mut(&id) {
                    s.create = false;
                    s.create_in_flight = false;
                }
            }
        }
        let mut again = Vec::new();
        for e in lost {
            for (id, reset) in e.objects {
                if let Some(s) = c.objects.get_mut(&id) {
                    s.tick = s.tick.min(reset);
                    if reset == 0 {
                        s.create_in_flight = false;
                    }
                }
            }
            for id in e.destroys {
                if !self.objects.contains_key(&id) {
                    c.destroys.push(id);
                }
            }
            again.extend(e.messages);
        }
        // Lost reliable messages go first again, in their order.
        for m in again.into_iter().rev() {
            if c.out.len() >= OUT_MAX {
                c.out.retain(|q| q.reliable());
            }
            if c.out.len() < OUT_MAX {
                c.out.push_front(m);
            }
        }
    }

    pub(super) fn send_state(&mut self, actor: i32, out: &mut Out) {
        let tick = self.core.tick;
        let master_raw = self.master_raw();
        let Some(c) = self.conns.get_mut(&actor) else {
            return;
        };
        if c.window.len() >= WINDOW_LIMIT {
            if c.acks_dirty
                && c.window.front().is_none_or(|f| {
                    distance(c.send_seq.wrapping_add(1), f.seq) < wire::SEQUENCE_SPAN - 1
                })
            {
                c.send_seq = c.send_seq.wrapping_add(1);
                let h = Header {
                    kind: wire::NOTIFY_ACKS,
                    channel: 0,
                    seq: c.send_seq,
                    ack: c.recv_seq,
                    mask: c.recv_mask,
                    group: 0,
                    index: 0,
                };
                c.acks_dirty = false;
                out.push((actor, h.bytes().to_vec()));
            }
            return;
        }
        let raw = c.raw();
        let mut b = Vec::with_capacity(512);
        b.extend_from_slice(&tick.to_le_bytes());
        b.extend_from_slice(&0i32.to_le_bytes());
        let mut messages = Vec::new();
        let mut one = Vec::new();
        let mut count = 0;
        while let Some(m) = c.out.front() {
            one.clear();
            m.write(&mut one);
            if count > 0 && b.len() - 8 + one.len() > MESSAGE_BYTES {
                break;
            }
            b.extend_from_slice(&one);
            count += 1;
            let Some(m) = c.out.pop_front() else {
                break;
            };
            if m.reliable() {
                messages.push(m);
            }
        }
        let message_bytes = (b.len() - 8) as i32;
        if let Some(dst) = b.get_mut(4..8) {
            dst.copy_from_slice(&message_bytes.to_le_bytes());
        }
        b.push(0);
        for v in [
            c.input_offset.val,
            c.input_offset.dev,
            c.packet_interval.val,
            c.packet_interval.dev,
        ] {
            put_ivar(&mut b, compress(v));
        }
        let n = c.destroys.len().min(4096);
        let destroys: Vec<u32> = if n == 0 {
            Vec::new()
        } else if n == c.destroys.len() {
            std::mem::take(&mut c.destroys)
        } else {
            c.destroys.drain(..n).collect()
        };
        for &id in &destroys {
            put_uvar(&mut b, u64::from(id));
        }
        put_uvar(&mut b, 0);
        // Objects: the server's structs (the lowest ids) first, then dynamic objects from a
        // rotating cursor so large spawns/late joins can't starve higher-id objects.
        let start = b.len();
        let mut sent = Vec::new();
        let mut hit_budget = false;
        let mut last_dynamic = c.object_cursor;
        for (id, o) in rotating_objects(&self.objects, MAX_RESERVED_ID, c.object_cursor) {
            if b.len() - start >= OBJECT_BYTES {
                hit_budget = true;
                break;
            }
            let s = c.objects.entry(*id).or_insert(SentObj {
                tick: 0,
                create: true,
                create_in_flight: false,
            });
            if s.tick == tick || (s.create && s.create_in_flight) {
                if *id > MAX_RESERVED_ID {
                    last_dynamic = *id;
                }
                continue;
            }
            let since = if s.create { 0 } else { s.tick };
            let owner = may_write(o.authority(), raw, master_raw);
            if write_object(&mut b, *id, o, since, owner, s.create) {
                // A lost create goes again whole, whichever of its packets went missing.
                sent.push((*id, if s.create { 0 } else { s.tick }));
                if s.create {
                    s.create_in_flight = true;
                }
            }
            s.tick = tick;
            if *id > MAX_RESERVED_ID {
                last_dynamic = *id;
            }
        }
        c.object_cursor = if hit_budget { last_dynamic } else { 0 };
        put_uvar(&mut b, 0);
        let (group, packets) = c.group(wire::GAME, &b);
        c.game_groups.insert(
            group,
            GameGroup {
                left: packets.len(),
                env: Envelope {
                    objects: sent,
                    destroys,
                    messages,
                },
            },
        );
        for p in packets {
            c.push(actor, p, out);
        }
    }

    pub(super) fn flush_stream(&mut self, actor: i32, out: &mut Out) {
        let Some(c) = self.conns.get_mut(&actor) else {
            return;
        };
        for _ in 0..STREAM_PER_TICK {
            if c.window.len() >= WINDOW_LIMIT {
                break;
            }
            let Some(p) = c
                .stream_resend
                .pop_front()
                .or_else(|| c.stream_out.pop_front())
            else {
                break;
            };
            c.push(actor, p, out);
        }
    }
}
