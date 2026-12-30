use super::*;

const MAX_PROPS_BYTES: usize = 64 * 1024;
const MAX_HISTORY_MSG_BYTES: usize = 16 * 1024;

fn value_bytes(v: &Value) -> usize {
    match v {
        Value::Str(s) => s.len(),
        Value::Bytes(b) => b.len(),
        Value::Bools(list) => list.len(),
        Value::Shorts(list) => list.len() * 2,
        Value::Ints(list) => list.len() * 4,
        Value::Floats(list) => list.len() * 4,
        Value::Longs(list) => list.len() * 8,
        Value::Doubles(list) => list.len() * 8,
        Value::Strs(list) => list.iter().map(String::len).sum(),
        Value::Objects(items) | Value::Jagged(items) => items.iter().map(value_bytes).sum(),
        Value::Hashtable(t) | Value::Dict(_, t) => table_bytes(t),
        Value::Hashtables(tables) | Value::Dicts(_, tables) => {
            tables.iter().map(Vec::as_slice).map(table_bytes).sum()
        }
        Value::Custom(_, b) => b.len(),
        Value::Customs(_, list) => list.iter().map(Vec::len).sum(),
        _ => 8,
    }
}

fn table_bytes(t: &[(Value, Value)]) -> usize {
    t.iter().map(|(k, v)| value_bytes(k) + value_bytes(v)).sum()
}

impl Chat {
    /// A Chat operation from a signed-in connection: the result code and the events.
    pub fn op(&mut self, conn: u64, req: &Request) -> (i16, Events) {
        let Some(u) = self.users.get(&conn) else {
            return (-3, vec![]);
        };
        let (app, me) = (u.app.clone(), u.id.clone());
        let p = &req.params;
        let mut out = Events::new();
        self.expire();
        let ret = match req.code {
            op::SUBSCRIBE => self.op_subscribe(conn, &app, &me, p, &mut out),
            op::UNSUBSCRIBE => self.op_unsubscribe(conn, &app, &me, p, &mut out),
            op::PUBLISH => self.op_publish(conn, &app, &me, p, &mut out),
            op::SEND_PRIVATE => self.op_send_private(&app, &me, p, &mut out),
            op::UPDATE_STATUS => self.op_update_status(conn, &app, &me, p, &mut out),
            op::ADD_FRIENDS => self.op_add_friends(conn, &app, p, &mut out),
            op::REMOVE_FRIENDS => self.op_remove_friends(conn, p),
            op::CHANNEL_HISTORY => self.op_channel_history(conn, &app, p, &mut out),
            op::SET_PROPERTIES => self.op_set_properties(conn, &app, &me, p, &mut out),
            _ => -2,
        };
        (ret, out)
    }

    fn op_subscribe(
        &mut self,
        conn: u64,
        app: &str,
        me: &str,
        p: &Params,
        out: &mut Events,
    ) -> i16 {
        let names = param(p, key::CHANNELS)
            .and_then(Value::as_strs)
            .unwrap_or_default();
        let history = param(p, key::HISTORY_LENGTH)
            .and_then(Value::as_i32)
            .unwrap_or(0);
        let after = param(p, key::MSG_IDS).and_then(Value::as_ints);
        let props_val = param(p, key::PROPERTIES);
        let raw_props = props_val.and_then(table_of);
        let props = props_val.and_then(props_of);
        let mut results = Vec::new();
        for (i, name) in names.iter().enumerate() {
            let mine = self.channels.get(app).map_or(0, |m| {
                m.values().filter(|c| c.subscribers.contains(&conn)).count()
            });
            let existing = self.channel(app, name);
            let known = existing.is_some();
            let already_in = existing.is_some_and(|c| c.subscribers.contains(&conn));
            if (!known && !self.room_for_channel()) || (mine >= MAX_SUBSCRIBED && !already_in) {
                results.push(false);
                continue;
            }
            let ch = self
                .channels
                .entry(app.to_string())
                .or_default()
                .entry(name.clone())
                .or_default();
            ch.active = std::time::Instant::now();
            if ch.subscribers.is_empty() {
                if let Some((max, publish)) = props {
                    ch.max_subscribers = max;
                    ch.publish_subscribers = publish;
                }
                if let Some(pairs) = raw_props {
                    let mut used = table_bytes(&ch.props);
                    for (k, v) in pairs {
                        if !matches!(
                            k.as_u8(),
                            Some(PROP_MAX_SUBSCRIBERS | PROP_PUBLISH_SUBSCRIBERS)
                        ) && !v.is_null()
                        {
                            let key_bytes = value_bytes(k);
                            let old = table_get(&ch.props, k);
                            let is_new = old.is_none();
                            let old_bytes =
                                old.map_or(0, |prev| key_bytes.saturating_add(value_bytes(prev)));
                            let new_bytes = key_bytes.saturating_add(value_bytes(v));
                            let next_used =
                                used.saturating_sub(old_bytes).saturating_add(new_bytes);
                            if (!is_new || ch.props.len() < 256) && next_used <= MAX_PROPS_BYTES {
                                table_set(&mut ch.props, k.clone(), v.clone());
                                used = next_used;
                            }
                        }
                    }
                }
            }
            let full = ch.max_subscribers > 0
                && ch.subscribers.len() as i32 >= ch.max_subscribers
                && !ch.subscribers.contains(&conn);
            results.push(!full);
            if full {
                continue;
            }
            let was_in = ch.subscribers.iter().any(|s| {
                self.users
                    .get(s)
                    .is_some_and(|x| x.app == app && x.id == me)
            });
            let newly = ch.subscribers.insert(conn);
            if newly && !was_in && ch.publish_subscribers {
                for s in ch.subscribers.iter().filter(|s| **s != conn) {
                    out.push((
                        *s,
                        event(
                            ev::USER_SUBSCRIBED,
                            vec![
                                (key::CHANNEL, Value::Str(name.clone())),
                                (key::USER_ID, Value::Str(me.to_string())),
                            ],
                        ),
                    ));
                }
            }
            // History: the last n (-1 all), or what came after the given id.
            let since = after.as_ref().and_then(|a| a.get(i).copied());
            let past: Vec<&(i32, String, Value)> = match (since, history) {
                (Some(id), _) => ch.history.iter().filter(|m| m.0 > id).collect(),
                (None, n) if n < 0 => ch.history.iter().collect(),
                (None, n) => ch.history.iter().rev().take(n as usize).rev().collect(),
            };
            if !past.is_empty() {
                out.push((conn, messages_event(name, &past)));
            }
        }
        let has_extra = names.iter().zip(results.iter()).any(|(n, ok)| {
            *ok && self
                .channel(app, n)
                .is_some_and(|ch| ch.publish_subscribers || !ch.props.is_empty())
        });
        let sub_events: Vec<(u64, EventMsg)> = if names.len() > 1 && has_extra {
            names
                .iter()
                .zip(results.iter())
                .map(|(n, ok)| {
                    let mut params = vec![
                        (key::CHANNELS, Value::Strs(vec![n.clone()])),
                        (key::SUBSCRIBE_RESULTS, Value::Bools(vec![*ok])),
                    ];
                    if *ok
                        && let Some(ch) = self.channel(app, n)
                        && (ch.publish_subscribers || !ch.props.is_empty())
                    {
                        params.push((key::PROPERTIES, props_value(ch)));
                        if ch.publish_subscribers {
                            params.push((
                                key::CHANNEL_SUBSCRIBERS,
                                Value::Strs(self.subscriber_ids(ch)),
                            ));
                        }
                    }
                    (conn, event(ev::SUBSCRIBE, params))
                })
                .collect()
        } else {
            let ok_single = results == [true];
            let extra = if names.len() == 1
                && ok_single
                && let Some(first) = names.first()
                && let Some(ch) = self.channel(app, first)
                && (ch.publish_subscribers || !ch.props.is_empty())
            {
                let props = props_value(ch);
                let subs = ch.publish_subscribers.then(|| self.subscriber_ids(ch));
                Some((props, subs))
            } else {
                None
            };
            let mut params = vec![
                (key::CHANNELS, Value::Strs(names)),
                (key::SUBSCRIBE_RESULTS, Value::Bools(results)),
            ];
            if let Some((props, subs)) = extra {
                params.push((key::PROPERTIES, props));
                if let Some(subs) = subs {
                    params.push((key::CHANNEL_SUBSCRIBERS, Value::Strs(subs)));
                }
            }
            vec![(conn, event(ev::SUBSCRIBE, params))]
        };
        // Subscribe events come before any history for them.
        out.splice(0..0, sub_events);
        0
    }

    fn op_unsubscribe(
        &mut self,
        conn: u64,
        app: &str,
        me: &str,
        p: &Params,
        out: &mut Events,
    ) -> i16 {
        let names = param(p, key::CHANNELS)
            .and_then(Value::as_strs)
            .unwrap_or_default();
        for name in &names {
            if let Some(ch) = self.channels.get_mut(app).and_then(|m| m.get_mut(name))
                && ch.subscribers.remove(&conn)
                && ch.publish_subscribers
            {
                let still_in = ch.subscribers.iter().any(|s| {
                    self.users
                        .get(s)
                        .is_some_and(|x| x.app == app && x.id == me)
                });
                if !still_in {
                    for s in &ch.subscribers {
                        out.push((
                            *s,
                            event(
                                ev::USER_UNSUBSCRIBED,
                                vec![
                                    (key::CHANNEL, Value::Str(name.clone())),
                                    (key::USER_ID, Value::Str(me.to_string())),
                                ],
                            ),
                        ));
                    }
                }
            }
        }
        self.prune_empty_channels();
        out.push((
            conn,
            event(ev::UNSUBSCRIBE, vec![(key::CHANNELS, Value::Strs(names))]),
        ));
        0
    }

    fn op_publish(&mut self, conn: u64, app: &str, me: &str, p: &Params, out: &mut Events) -> i16 {
        let Some(name) = param(p, key::CHANNEL).and_then(Value::as_str) else {
            return -6;
        };
        let message = param(p, key::MESSAGE).cloned().unwrap_or(Value::Null);
        if value_bytes(&message) > MAX_HISTORY_MSG_BYTES {
            return -6;
        }
        // Only into a channel one is subscribed to, as Photon Chat has it.
        let Some(ch) = self
            .channel_mut(app, name)
            .filter(|c| c.subscribers.contains(&conn))
        else {
            return -3;
        };
        ch.active = std::time::Instant::now();
        ch.last_id = ch.last_id.wrapping_add(1);
        let id = ch.last_id;
        ch.history.push_back((id, me.to_string(), message));
        while ch.history.len() > HISTORY {
            ch.history.pop_front();
        }
        if let Some(last) = ch.history.back() {
            let e = messages_event(name, &[last]);
            for s in &ch.subscribers {
                out.push((*s, e.clone()));
            }
        }
        0
    }

    fn op_send_private(&mut self, app: &str, me: &str, p: &Params, out: &mut Events) -> i16 {
        let Some(to) = param(p, key::USER_ID)
            .and_then(Value::as_str)
            .map(str::to_owned)
        else {
            return -6;
        };
        let message = param(p, key::MESSAGE).cloned().unwrap_or(Value::Null);
        if value_bytes(&message) > MAX_HISTORY_MSG_BYTES {
            return -6;
        }
        let key = private_key(app, me, &to);
        if !self.private_ids.contains_key(&key) && self.private_ids.len() >= MAX_CHANNELS {
            return -3;
        }
        let (last_id, active) = self
            .private_ids
            .entry(key)
            .or_insert_with(|| (0, std::time::Instant::now()));
        *active = std::time::Instant::now();
        *last_id = last_id.wrapping_add(1);
        let id = *last_id;
        let base = vec![
            (key::SENDER, Value::Str(me.to_string())),
            (key::MESSAGE, message),
            (key::MSG_ID, Value::Int(id)),
        ];
        for c in self.conns_of(app, &to) {
            out.push((c, event(ev::PRIVATE_MESSAGE, base.clone())));
        }
        // The sender's copy names the receiver.
        if to != me {
            let mut mine = base;
            mine.push((key::USER_ID, Value::Str(to)));
            for c in self.conns_of(app, me) {
                out.push((c, event(ev::PRIVATE_MESSAGE, mine.clone())));
            }
        }
        0
    }

    fn op_update_status(
        &mut self,
        conn: u64,
        app: &str,
        me: &str,
        p: &Params,
        out: &mut Events,
    ) -> i16 {
        let status = param(p, key::STATUS)
            .and_then(Value::as_i32)
            .unwrap_or(ONLINE);
        let skip = param(p, key::SKIP_MESSAGE)
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let message = if skip {
            None
        } else {
            Some(param(p, key::MESSAGE).cloned().unwrap_or(Value::Null))
        };
        for c in self.conns_of(app, me) {
            if let Some(u) = self.users.get_mut(&c) {
                u.status = status;
                if !skip {
                    u.message = message.clone();
                }
            }
        }
        let Some(u) = self.users.get(&conn) else {
            return -3;
        };
        let e = Self::status_event(u, status, message.as_ref());
        for w in self.watchers(app, me) {
            out.push((w, e.clone()));
        }
        0
    }

    fn op_add_friends(&mut self, conn: u64, app: &str, p: &Params, out: &mut Events) -> i16 {
        let friends = param(p, key::FRIENDS)
            .and_then(Value::as_strs)
            .unwrap_or_default();
        if let Some(u) = self.users.get_mut(&conn) {
            const MAX_FRIENDS: usize = 256;
            for f in &friends {
                if u.friends.len() >= MAX_FRIENDS {
                    break;
                }
                u.friends.insert(f.clone());
            }
        }
        // Friends already online say so at once; offline friends report OFFLINE (0).
        for f in &friends {
            if let Some(c) = self.conns_of(app, f).first()
                && let Some(fu) = self.users.get(c)
            {
                out.push((conn, Self::status_event(fu, fu.status, fu.message.as_ref())));
            } else {
                out.push((
                    conn,
                    event(
                        ev::STATUS_UPDATE,
                        vec![
                            (key::SENDER, Value::Str(f.clone())),
                            (key::STATUS, Value::Int(OFFLINE)),
                        ],
                    ),
                ));
            }
        }
        0
    }

    fn op_remove_friends(&mut self, conn: u64, p: &Params) -> i16 {
        let friends = param(p, key::FRIENDS)
            .and_then(Value::as_strs)
            .unwrap_or_default();
        if let Some(u) = self.users.get_mut(&conn) {
            for f in &friends {
                u.friends.remove(f);
            }
        }
        0
    }

    fn op_channel_history(&self, conn: u64, app: &str, p: &Params, out: &mut Events) -> i16 {
        let Some(name) = param(p, key::CHANNEL).and_then(Value::as_str) else {
            return -6;
        };
        let n = param(p, key::HISTORY_LENGTH)
            .and_then(Value::as_i32)
            .unwrap_or(-1);
        let Some(ch) = self
            .channel(app, name)
            .filter(|c| c.subscribers.contains(&conn))
        else {
            return -3;
        };
        let past: Vec<&(i32, String, Value)> = if n < 0 {
            ch.history.iter().collect()
        } else {
            ch.history.iter().rev().take(n as usize).rev().collect()
        };
        if !past.is_empty() {
            out.push((conn, messages_event(name, &past)));
        }
        0
    }

    fn op_set_properties(
        &mut self,
        conn: u64,
        app: &str,
        me: &str,
        p: &Params,
        out: &mut Events,
    ) -> i16 {
        let Some(name) = param(p, key::CHANNEL)
            .and_then(Value::as_str)
            .map(str::to_owned)
        else {
            return -6;
        };
        let Some(update) = param(p, key::PROPERTIES).and_then(table_of) else {
            return -6;
        };
        let target_user = param(p, key::USER_ID)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let expected = param(p, key::EXPECTED_VALUES).and_then(table_of);
        let broadcast = param(p, key::BROADCAST)
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let Some(ch) = self
            .channel_mut(app, &name)
            .filter(|c| c.subscribers.contains(&conn))
        else {
            return -3;
        };
        ch.active = std::time::Instant::now();
        if let Some(target) = &target_user {
            const MAX_USER_PROPS: usize = 256;
            if !ch.user_props.contains_key(target) && ch.user_props.len() >= MAX_USER_PROPS {
                return -6;
            }
            let cur = ch.user_props.entry(target.clone()).or_default();
            if let Some(exp) = expected {
                let ok = exp
                    .iter()
                    .all(|(k, v)| table_get(cur, k).map_or(v.is_null(), |h| h == v));
                if !ok {
                    return -6;
                }
            }
            let mut next = cur.clone();
            for (k, v) in update {
                if v.is_null() {
                    table_remove(&mut next, k);
                } else {
                    table_set(&mut next, k.clone(), v.clone());
                }
            }
            if next.len() > 256 || table_bytes(&next) > MAX_PROPS_BYTES {
                return -6;
            }
            *cur = next;
        } else {
            if let Some(exp) = expected {
                let ok = exp.iter().all(|(k, v)| {
                    let have = match k.as_u8() {
                        Some(PROP_MAX_SUBSCRIBERS) => Some(Value::Int(ch.max_subscribers)),
                        Some(PROP_PUBLISH_SUBSCRIBERS) => Some(Value::Bool(ch.publish_subscribers)),
                        _ => table_get(&ch.props, k).cloned(),
                    };
                    have.map_or(v.is_null(), |h| h == *v)
                });
                if !ok {
                    return -6;
                }
            }
            let mut next = ch.props.clone();
            let (mut max_sub, mut pub_sub) = (ch.max_subscribers, ch.publish_subscribers);
            for (k, v) in update {
                match k.as_u8() {
                    Some(PROP_MAX_SUBSCRIBERS) => {
                        if let Some(n) = v.as_i32() {
                            max_sub = n;
                        }
                    }
                    Some(PROP_PUBLISH_SUBSCRIBERS) => {
                        if let Some(b) = v.as_bool() {
                            pub_sub = b;
                        }
                    }
                    _ if v.is_null() => table_remove(&mut next, k),
                    _ => table_set(&mut next, k.clone(), v.clone()),
                }
            }
            if next.len() > 256 || table_bytes(&next) > MAX_PROPS_BYTES {
                return -6;
            }
            ch.props = next;
            ch.max_subscribers = max_sub;
            ch.publish_subscribers = pub_sub;
        }
        if broadcast {
            let mut ev_params = vec![
                (key::CHANNEL, Value::Str(name)),
                (
                    key::PROPERTIES,
                    Value::Dict(
                        DictTy {
                            key: Ty::Any,
                            val: Ty::Any,
                        },
                        update.to_vec(),
                    ),
                ),
                (key::SENDER, Value::Str(me.to_string())),
            ];
            if let Some(target) = target_user {
                ev_params.push((key::USER_ID, Value::Str(target)));
            }
            let e = event(ev::PROPERTIES_CHANGED, ev_params);
            for s in &ch.subscribers {
                out.push((*s, e.clone()));
            }
        }
        0
    }
}
