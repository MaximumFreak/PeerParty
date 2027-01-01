use super::*;

fn req(code: u8, params: Params) -> Request {
    Request { code, params }
}

fn codes(e: &Events, to: u64) -> Vec<u8> {
    e.iter()
        .filter(|(c, _)| *c == to)
        .map(|(_, e)| e.code)
        .collect()
}

#[test]
fn channels_private_messages_and_friends() {
    let mut chat = Chat::default();
    chat.signed_in(1, "app", "ann", None);
    chat.signed_in(2, "app", "bob", None);
    chat.signed_in(3, "other", "bob", None);
    // Ann subscribes to a channel that publishes its subscribers, then Bob joins.
    let props = Value::Dict(
        DictTy {
            key: Ty::Any,
            val: Ty::Any,
        },
        vec![(Value::Byte(254), Value::Bool(true))],
    );
    let (r, e) = chat.op(
        1,
        &req(
            op::SUBSCRIBE,
            vec![
                (key::CHANNELS, Value::Strs(vec!["lobby".into()])),
                (key::PROPERTIES, props),
            ],
        ),
    );
    assert_eq!(r, 0);
    assert_eq!(codes(&e, 1), vec![ev::SUBSCRIBE]);
    let (_, e) = chat.op(
        2,
        &req(
            op::SUBSCRIBE,
            vec![(key::CHANNELS, Value::Strs(vec!["lobby".into()]))],
        ),
    );
    assert_eq!(codes(&e, 1), vec![ev::USER_SUBSCRIBED]);
    let sub = &e
        .iter()
        .find(|(c, e)| *c == 2 && e.code == ev::SUBSCRIBE)
        .unwrap()
        .1;
    assert_eq!(
        param(&sub.params, key::CHANNEL_SUBSCRIBERS),
        Some(&Value::Strs(vec!["ann".into(), "bob".into()]))
    );
    // A message reaches both subscribers; history comes back to a late subscriber.
    let (_, e) = chat.op(
        1,
        &req(
            op::PUBLISH,
            vec![
                (key::CHANNEL, Value::Str("lobby".into())),
                (key::MESSAGE, Value::Str("hi".into())),
            ],
        ),
    );
    assert_eq!(codes(&e, 1), vec![ev::CHAT_MESSAGES]);
    assert_eq!(codes(&e, 2), vec![ev::CHAT_MESSAGES]);
    assert_eq!(
        param(&e[0].1.params, key::SENDERS),
        Some(&Value::Strs(vec!["ann".into()]))
    );
    chat.signed_in(4, "app", "cat", None);
    let (_, e) = chat.op(
        4,
        &req(
            op::SUBSCRIBE,
            vec![
                (key::CHANNELS, Value::Strs(vec!["lobby".into()])),
                (key::HISTORY_LENGTH, Value::Int(-1)),
            ],
        ),
    );
    assert_eq!(codes(&e, 4), vec![ev::SUBSCRIBE, ev::CHAT_MESSAGES]);
    // A private message: to Bob in this app only, and a copy back naming Bob.
    let (_, e) = chat.op(
        1,
        &req(
            op::SEND_PRIVATE,
            vec![
                (key::USER_ID, Value::Str("bob".into())),
                (key::MESSAGE, Value::Str("psst".into())),
            ],
        ),
    );
    assert_eq!(codes(&e, 2), vec![ev::PRIVATE_MESSAGE]);
    assert!(codes(&e, 3).is_empty());
    let mine = &e.iter().find(|(c, _)| *c == 1).unwrap().1;
    assert_eq!(
        param(&mine.params, key::USER_ID),
        Some(&Value::Str("bob".into()))
    );
    // Friends: Bob is online at once; offline friend reports OFFLINE (0).
    let (_, e) = chat.op(
        1,
        &req(
            op::ADD_FRIENDS,
            vec![(
                key::FRIENDS,
                Value::Strs(vec!["bob".into(), "nobody".into()]),
            )],
        ),
    );
    assert_eq!(codes(&e, 1), vec![ev::STATUS_UPDATE, ev::STATUS_UPDATE]);
    assert_eq!(
        param(&e[0].1.params, key::STATUS),
        Some(&Value::Int(ONLINE))
    );
    assert_eq!(
        param(&e[1].1.params, key::SENDER),
        Some(&Value::Str("nobody".into()))
    );
    assert_eq!(
        param(&e[1].1.params, key::STATUS),
        Some(&Value::Int(OFFLINE))
    );
    let (_, e) = chat.op(
        2,
        &req(
            op::UPDATE_STATUS,
            vec![
                (key::STATUS, Value::Int(3)),
                (key::MESSAGE, Value::Str("brb".into())),
            ],
        ),
    );
    assert_eq!(param(&e[0].1.params, key::STATUS), Some(&Value::Int(3)));
    assert_eq!(e[0].0, 1);
    let e = chat.gone(2);
    assert!(
        e.iter()
            .any(|(c, e)| *c == 1 && e.code == ev::USER_UNSUBSCRIBED)
    );
    assert!(e.iter().any(|(c, e)| *c == 1
        && e.code == ev::STATUS_UPDATE
        && param(&e.params, key::STATUS) == Some(&Value::Int(OFFLINE))));
}

#[test]
fn full_channels_refuse_and_unknown_ops_fail() {
    let mut chat = Chat::default();
    for (c, u) in [(1, "a"), (2, "b")] {
        chat.signed_in(c, "app", u, None);
    }
    let props = Value::Hashtable(vec![(Value::Byte(255), Value::Int(1))]);
    chat.op(
        1,
        &req(
            op::SUBSCRIBE,
            vec![
                (key::CHANNELS, Value::Strs(vec!["x".into()])),
                (key::PROPERTIES, props),
            ],
        ),
    );
    let (_, e) = chat.op(
        2,
        &req(
            op::SUBSCRIBE,
            vec![(key::CHANNELS, Value::Strs(vec!["x".into()]))],
        ),
    );
    assert_eq!(
        param(&e[0].1.params, key::SUBSCRIBE_RESULTS),
        Some(&Value::Bools(vec![false]))
    );
    assert_eq!(chat.op(1, &req(77, vec![])).0, -2);
    // Publishing and reading history need the channel subscribed.
    let (r, e) = chat.op(
        2,
        &req(
            op::PUBLISH,
            vec![
                (key::CHANNEL, Value::Str("x".into())),
                (key::MESSAGE, Value::Str("hi".into())),
            ],
        ),
    );
    assert_eq!(r, -3);
    assert!(e.is_empty());
    let (r, e) = chat.op(
        2,
        &req(
            op::CHANNEL_HISTORY,
            vec![(key::CHANNEL, Value::Str("x".into()))],
        ),
    );
    assert_eq!(r, -3);
    assert!(e.is_empty());
}

/// A chat user id is the first PeerParty player's who signed in as it.
#[test]
fn a_user_id_names_one_player() {
    let mut chat = Chat::default();
    assert!(chat.signed_in(1, "app", "ann", Some([1; 16])));
    assert!(
        !chat.signed_in(2, "app", "ann", Some([2; 16])),
        "another player as Ann"
    );
    assert!(
        chat.signed_in(3, "app", "ann", Some([1; 16])),
        "Ann's second connection"
    );
    assert!(
        chat.signed_in(4, "other", "ann", Some([2; 16])),
        "another app's Ann"
    );
}

#[test]
fn private_msg_ids_persist_and_multi_conn_subscribers_deduplicate() {
    let mut chat = Chat::default();
    chat.signed_in(1, "app", "ann", None);
    chat.signed_in(2, "app", "bob", None);
    chat.signed_in(3, "app", "bob", None);
    // Consecutive private messages increment MSG_ID across operations instead of
    // being wiped by expire() or colliding with public channels containing ':'.
    let (_, e1) = chat.op(
        1,
        &req(
            op::SEND_PRIVATE,
            vec![
                (key::USER_ID, Value::Str("bob".into())),
                (key::MESSAGE, Value::Str("m1".into())),
            ],
        ),
    );
    let (_, e2) = chat.op(
        2,
        &req(
            op::SEND_PRIVATE,
            vec![
                (key::USER_ID, Value::Str("ann".into())),
                (key::MESSAGE, Value::Str("m2".into())),
            ],
        ),
    );
    let id1 = param(&e1[0].1.params, key::MSG_ID);
    let id2 = param(&e2[0].1.params, key::MSG_ID);
    assert_eq!(id1, Some(&Value::Int(1)));
    assert_eq!(id2, Some(&Value::Int(2)));

    // Both of Bob's connections subscribe to a channel with PublishSubscribers + MaxSubscribers=2.
    let props = Value::Dict(
        DictTy {
            key: Ty::Any,
            val: Ty::Any,
        },
        vec![
            (Value::Byte(PROP_MAX_SUBSCRIBERS), Value::Int(2)),
            (Value::Byte(PROP_PUBLISH_SUBSCRIBERS), Value::Bool(true)),
        ],
    );
    chat.op(
        2,
        &req(
            op::SUBSCRIBE,
            vec![
                (key::CHANNELS, Value::Strs(vec!["ann:bob".into()])),
                (key::PROPERTIES, props),
            ],
        ),
    );
    let (_, e) = chat.op(
        3,
        &req(
            op::SUBSCRIBE,
            vec![(key::CHANNELS, Value::Strs(vec!["ann:bob".into()]))],
        ),
    );
    let sub = &e
        .iter()
        .find(|(c, e)| *c == 3 && e.code == ev::SUBSCRIBE)
        .unwrap()
        .1;
    assert_eq!(
        param(&sub.params, key::CHANNEL_SUBSCRIBERS),
        Some(&Value::Strs(vec!["bob".into()]))
    );
    assert!(!e.iter().any(|(_, e)| e.code == ev::USER_SUBSCRIBED));

    // A third connection is refused because MaxSubscribers=2, and does not receive CHANNEL_SUBSCRIBERS.
    let (_, refused) = chat.op(
        1,
        &req(
            op::SUBSCRIBE,
            vec![(key::CHANNELS, Value::Strs(vec!["ann:bob".into()]))],
        ),
    );
    assert_eq!(
        param(&refused[0].1.params, key::SUBSCRIBE_RESULTS),
        Some(&Value::Bools(vec![false]))
    );
    assert_eq!(param(&refused[0].1.params, key::CHANNEL_SUBSCRIBERS), None);

    // Unsubscribing one of Bob's connections while the other stays subscribed does not emit USER_UNSUBSCRIBED.
    let (_, unsub) = chat.op(
        2,
        &req(
            op::UNSUBSCRIBE,
            vec![(key::CHANNELS, Value::Strs(vec!["ann:bob".into()]))],
        ),
    );
    assert!(!unsub.iter().any(|(_, e)| e.code == ev::USER_UNSUBSCRIBED));
}

#[test]
fn set_properties_and_multi_channel_subscribe() {
    let mut chat = Chat::default();
    chat.signed_in(1, "app", "ann", None);
    chat.signed_in(2, "app", "bob", None);

    // Ann subscribes to two channels with PublishSubscribers enabled.
    let props = Value::Dict(
        DictTy {
            key: Ty::Any,
            val: Ty::Any,
        },
        vec![
            (Value::Byte(PROP_PUBLISH_SUBSCRIBERS), Value::Bool(true)),
            (Value::Str("topic".into()), Value::Str("general".into())),
        ],
    );
    let (r, e) = chat.op(
        1,
        &req(
            op::SUBSCRIBE,
            vec![
                (key::CHANNELS, Value::Strs(vec!["c1".into(), "c2".into()])),
                (key::PROPERTIES, props),
            ],
        ),
    );
    assert_eq!(r, 0);
    // Multi-channel subscribe with PublishSubscribers emits per-channel SUBSCRIBE events
    // carrying CHANNEL_SUBSCRIBERS and PROPERTIES.
    let subs: Vec<&EventMsg> = e
        .iter()
        .filter(|(c, ev)| *c == 1 && ev.code == ev::SUBSCRIBE)
        .map(|(_, ev)| ev)
        .collect();
    assert_eq!(subs.len(), 2);
    assert_eq!(
        param(&subs[0].params, key::CHANNEL_SUBSCRIBERS),
        Some(&Value::Strs(vec!["ann".into()]))
    );
    assert!(param(&subs[0].params, key::PROPERTIES).is_some());

    // Bob subscribes to c1, then Ann updates a channel property via SET_PROPERTIES.
    chat.op(
        2,
        &req(
            op::SUBSCRIBE,
            vec![(key::CHANNELS, Value::Strs(vec!["c1".into()]))],
        ),
    );
    let (r, e) = chat.op(
        1,
        &req(
            op::SET_PROPERTIES,
            vec![
                (key::CHANNEL, Value::Str("c1".into())),
                (
                    key::PROPERTIES,
                    Value::Hashtable(vec![(
                        Value::Str("topic".into()),
                        Value::Str("updated".into()),
                    )]),
                ),
            ],
        ),
    );
    assert_eq!(r, 0);
    assert_eq!(ev::PROPERTIES_CHANGED, 7);
    assert_eq!(codes(&e, 1), vec![ev::PROPERTIES_CHANGED]);
    assert_eq!(codes(&e, 2), vec![ev::PROPERTIES_CHANGED]);
    assert_eq!(
        param(&e[0].1.params, key::CHANNEL),
        Some(&Value::Str("c1".into()))
    );
}

#[test]
fn nested_channels_isolate_apps_and_prune_empty_entries() {
    let mut chat = Chat::default();
    chat.signed_in(1, "app-a", "ann", None);
    chat.signed_in(2, "app-b", "bob", None);

    // Subscribe both apps to the same channel name.
    let sub = req(
        op::SUBSCRIBE,
        vec![(key::CHANNELS, Value::Strs(vec!["room".into()]))],
    );
    assert_eq!(chat.op(1, &sub).0, 0);
    assert_eq!(chat.op(2, &sub).0, 0);
    assert_eq!(chat.channel_count(), 2);
    assert!(chat.channel("app-a", "room").is_some());
    assert!(chat.channel("app-b", "room").is_some());
    assert!(chat.channel("app-c", "room").is_none());

    // Publish only reaches subscribers in the same app and records history only there.
    let (_, e) = chat.op(
        1,
        &req(
            op::PUBLISH,
            vec![
                (key::CHANNEL, Value::Str("room".into())),
                (key::MESSAGE, Value::Str("hello-a".into())),
            ],
        ),
    );
    assert_eq!(codes(&e, 1), vec![ev::CHAT_MESSAGES]);
    assert!(codes(&e, 2).is_empty());

    let (_, hist_a) = chat.op(
        1,
        &req(
            op::CHANNEL_HISTORY,
            vec![(key::CHANNEL, Value::Str("room".into()))],
        ),
    );
    assert_eq!(codes(&hist_a, 1), vec![ev::CHAT_MESSAGES]);
    let (_, hist_b) = chat.op(
        2,
        &req(
            op::CHANNEL_HISTORY,
            vec![(key::CHANNEL, Value::Str("room".into()))],
        ),
    );
    assert!(hist_b.is_empty());

    // Unsubscribing from an empty-history channel prunes both inner channel and outer app entry.
    let unsub = req(
        op::UNSUBSCRIBE,
        vec![(key::CHANNELS, Value::Strs(vec!["room".into()]))],
    );
    assert_eq!(chat.op(2, &unsub).0, 0);
    assert!(chat.channel("app-b", "room").is_none());
    assert!(!chat.channels.contains_key("app-b"));
    assert_eq!(chat.channel_count(), 1);

    // Channel with history stays until expire() or gone().
    assert_eq!(chat.op(1, &unsub).0, 0);
    assert!(chat.channel("app-a", "room").is_some());
    assert_eq!(chat.channel_count(), 1);

    // Subscribe and unsubscribe a fresh channel in app-c to verify complete cleanup.
    chat.signed_in(3, "app-c", "cat", None);
    let sub_tmp = req(
        op::SUBSCRIBE,
        vec![(key::CHANNELS, Value::Strs(vec!["tmp".into()]))],
    );
    let unsub_tmp = req(
        op::UNSUBSCRIBE,
        vec![(key::CHANNELS, Value::Strs(vec!["tmp".into()]))],
    );
    assert_eq!(chat.op(3, &sub_tmp).0, 0);
    assert!(chat.channels.contains_key("app-c"));
    assert_eq!(chat.op(3, &unsub_tmp).0, 0);
    assert!(!chat.channels.contains_key("app-c"));
    assert_eq!(chat.channel_count(), 1);
}

#[test]
fn subscribe_initial_props_and_private_messages_enforce_size_caps() {
    let mut chat = Chat::default();
    chat.signed_in(1, "app", "ann", None);
    chat.signed_in(2, "app", "bob", None);

    // Initial subscribe properties larger than MAX_PROPS_BYTES (64 KiB) are skipped.
    let props = Value::Hashtable(vec![
        (Value::Str("ok".into()), Value::Str("yes".into())),
        (Value::Str("huge".into()), Value::Str("x".repeat(65 * 1024))),
    ]);
    let (r, _) = chat.op(
        1,
        &req(
            op::SUBSCRIBE,
            vec![
                (key::CHANNELS, Value::Strs(vec!["sized".into()])),
                (key::PROPERTIES, props),
            ],
        ),
    );
    assert_eq!(r, 0);
    let ch = chat.channel("app", "sized").expect("channel exists");
    assert_eq!(
        table_get(&ch.props, &Value::Str("ok".into())),
        Some(&Value::Str("yes".into()))
    );
    assert_eq!(table_get(&ch.props, &Value::Str("huge".into())), None);

    // Private messages exceeding MAX_HISTORY_MSG_BYTES (16 KiB) are rejected without fan-out.
    let (r_priv, e_priv) = chat.op(
        1,
        &req(
            op::SEND_PRIVATE,
            vec![
                (key::USER_ID, Value::Str("bob".into())),
                (key::MESSAGE, Value::Str("m".repeat(16 * 1024 + 1))),
            ],
        ),
    );
    assert_eq!(r_priv, -6);
    assert!(e_priv.is_empty());
}

#[test]
fn add_friends_only_emits_status_for_newly_inserted_up_to_cap() {
    let mut chat = Chat::default();
    chat.signed_in(1, "app", "ann", None);

    let list: Vec<String> = (0..300).map(|i| format!("f{i}")).collect();
    let (r, e) = chat.op(
        1,
        &req(op::ADD_FRIENDS, vec![(key::FRIENDS, Value::Strs(list))]),
    );
    assert_eq!(r, 0);
    assert_eq!(e.len(), 256);
    assert!(
        e.iter()
            .all(|(c, ev)| *c == 1 && ev.code == ev::STATUS_UPDATE)
    );
    assert_eq!(chat.users.get(&1).map(|u| u.friends.len()), Some(256));

    // Duplicates and extras past MAX_FRIENDS emit no additional status events.
    let (r2, e2) = chat.op(
        1,
        &req(
            op::ADD_FRIENDS,
            vec![(key::FRIENDS, Value::Strs(vec!["f0".into(), "f999".into()]))],
        ),
    );
    assert_eq!(r2, 0);
    assert!(e2.is_empty());
}
