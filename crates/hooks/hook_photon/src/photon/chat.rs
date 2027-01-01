//! Photon Chat on the LAN: public channels, private messages, friends' statuses.
//!
//! A ChatClient signs in on the name server like a Realtime client, then connects to
//! the "front end" address it got back (PeerParty's master server) with Init app
//! "chat" and authenticates there with the token. From then on its operations are
//! Chat's (codes 0-8), answered here on the master server's connection. Every copy's
//! chat clients meet on the one PeerParty that hosts Photon, so channels, private
//! messages and friends work across the LAN.
//!
//! Codes and payloads from Photon Chat's client (ChatOperationCode, ChatEventCode,
//! ChatParameterCode, ChatClient's event handlers), which reads:
//! - Subscribe (event 5): Channels (string[]), SubscribeResults (bool[]), and for a
//!   channel that publishes its subscribers, Properties and ChannelSubscribers.
//! - ChatMessages (0): Messages (object[]), Senders (string[]), Channel, MsgId (the
//!   last message's id).
//! - PrivateMessage (2): Message, Sender, MsgId; the sender's own copy also carries
//!   UserId (the receiver), which names the private channel on its side.
//! - StatusUpdate (4): Sender, Status, and Message unless the update skipped it.
//! - Unsubscribe (6): Channels. UserSubscribed / UserUnsubscribed (8 / 9): Channel,
//!   UserId.
//! Operation responses carry nothing the client reads (it waits for the events).
//! Not kept: web flags, channel properties other than MaxSubscribers and
//! PublishSubscribers, user properties, encrypted private messages' encryption (they
//! arrive as plain messages on the LAN).

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

mod ops;

use super::value::*;

pub mod op {
    pub const SUBSCRIBE: u8 = 0;
    pub const UNSUBSCRIBE: u8 = 1;
    pub const PUBLISH: u8 = 2;
    pub const SEND_PRIVATE: u8 = 3;
    pub const CHANNEL_HISTORY: u8 = 4;
    pub const UPDATE_STATUS: u8 = 5;
    pub const ADD_FRIENDS: u8 = 6;
    pub const REMOVE_FRIENDS: u8 = 7;
    pub const SET_PROPERTIES: u8 = 8;
}

pub mod ev {
    pub const CHAT_MESSAGES: u8 = 0;
    pub const PRIVATE_MESSAGE: u8 = 2;
    pub const STATUS_UPDATE: u8 = 4;
    pub const SUBSCRIBE: u8 = 5;
    pub const UNSUBSCRIBE: u8 = 6;
    pub const PROPERTIES_CHANGED: u8 = 7;
    pub const USER_SUBSCRIBED: u8 = 8;
    pub const USER_UNSUBSCRIBED: u8 = 9;
}

pub mod key {
    pub const CHANNELS: u8 = 0;
    pub const CHANNEL: u8 = 1;
    pub const MESSAGES: u8 = 2;
    pub const MESSAGE: u8 = 3;
    pub const SENDERS: u8 = 4;
    pub const SENDER: u8 = 5;
    pub const MSG_ID: u8 = 8;
    pub const MSG_IDS: u8 = 9;
    pub const STATUS: u8 = 10;
    pub const FRIENDS: u8 = 11;
    pub const SKIP_MESSAGE: u8 = 12;
    pub const HISTORY_LENGTH: u8 = 14;
    pub const SUBSCRIBE_RESULTS: u8 = 15;
    pub const PROPERTIES: u8 = 22;
    pub const CHANNEL_SUBSCRIBERS: u8 = 23;
    pub const EXPECTED_VALUES: u8 = 25;
    pub const BROADCAST: u8 = 26;
    pub const USER_ID: u8 = 225;
}

/// ChannelWellKnownProperties.
const PROP_MAX_SUBSCRIBERS: u8 = 255;
const PROP_PUBLISH_SUBSCRIBERS: u8 = 254;
/// ChatUserStatus.Offline / Online.
pub const OFFLINE: i32 = 0;
pub const ONLINE: i32 = 2;
/// Messages kept per channel for history requests.
const HISTORY: usize = 100;
/// The most channels kept (per PeerParty, every app together), and the most one
/// connection may be subscribed to: past them, new channels are refused.
const MAX_CHANNELS: usize = 4096;
const MAX_SUBSCRIBED: usize = 256;
/// How long a channel nobody is subscribed to keeps its history.
const IDLE_KEEP: std::time::Duration = std::time::Duration::from_secs(600);

struct Channel {
    subscribers: BTreeSet<u64>,
    history: VecDeque<(i32, String, Value)>,
    last_id: i32,
    max_subscribers: i32,
    publish_subscribers: bool,
    props: Table,
    user_props: HashMap<String, Table>,
    /// When something last happened in it (for IDLE_KEEP).
    active: std::time::Instant,
}

impl Default for Channel {
    fn default() -> Channel {
        Channel {
            subscribers: BTreeSet::new(),
            history: VecDeque::new(),
            last_id: 0,
            max_subscribers: 0,
            publish_subscribers: false,
            props: Vec::new(),
            user_props: HashMap::new(),
            active: std::time::Instant::now(),
        }
    }
}

struct User {
    app: String,
    id: String,
    friends: BTreeSet<String>,
    status: i32,
    message: Option<Value>,
}

/// A PeerParty player's id (`PeerId`'s bytes).
pub type Player = [u8; 16];

/// Events for connections, in order.
pub type Events = Vec<(u64, EventMsg)>;

#[derive(Default)]
pub struct Chat {
    users: BTreeMap<u64, User>,
    /// app id -> channel name -> Channel.
    channels: HashMap<String, HashMap<String, Channel>>,
    /// (app id, low user id, high user id) -> (last MsgId, last active), kept separate
    /// from public channels so expire() and UNSUBSCRIBE don't wipe private MsgId
    /// counters and public channels with ':' in their name don't collide.
    private_ids: HashMap<(String, String, String), (i32, std::time::Instant)>,
    /// (app id, user id) -> the PeerParty player who first signed in as it: a user id
    /// names one player (another can't sign in as them and read their private
    /// messages or speak for them).
    owners: HashMap<(String, String), Player>,
}

fn event(code: u8, params: Params) -> EventMsg {
    EventMsg { code, params }
}

impl Chat {
    /// A chat client signed in on connection `conn`, as PeerParty player `player` when
    /// known. False when that user id is another player's.
    pub fn signed_in(&mut self, conn: u64, app: &str, user: &str, player: Option<Player>) -> bool {
        if let Some(p) = player {
            let key = (app.to_string(), user.to_string());
            match self.owners.get(&key) {
                Some(owner) if *owner != p => return false,
                Some(_) => {}
                None => {
                    if self.owners.len() >= 4096 {
                        // Ids no connection uses any more go first.
                        let users = &self.users;
                        self.owners
                            .retain(|(a, u), _| users.values().any(|x| &x.app == a && &x.id == u));
                    }
                    self.owners.insert(key, p);
                }
            }
        }
        self.users.insert(
            conn,
            User {
                app: app.into(),
                id: user.into(),
                friends: BTreeSet::new(),
                status: ONLINE,
                message: None,
            },
        );
        true
    }

    fn channel(&self, app: &str, name: &str) -> Option<&Channel> {
        self.channels.get(app).and_then(|m| m.get(name))
    }

    fn channel_mut(&mut self, app: &str, name: &str) -> Option<&mut Channel> {
        self.channels.get_mut(app).and_then(|m| m.get_mut(name))
    }

    fn channel_count(&self) -> usize {
        self.channels.values().map(HashMap::len).sum()
    }

    fn prune_empty_channels(&mut self) {
        self.channels.retain(|_, app_channels| {
            app_channels.retain(|_, c| !c.subscribers.is_empty() || !c.history.is_empty());
            !app_channels.is_empty()
        });
    }

    /// Forgets channels nobody is subscribed to that have been quiet for IDLE_KEEP.
    fn expire(&mut self) {
        self.channels.retain(|_, app_channels| {
            app_channels.retain(|_, c| {
                !c.subscribers.is_empty()
                    || (!c.history.is_empty() && c.active.elapsed() < IDLE_KEEP)
            });
            !app_channels.is_empty()
        });
        self.private_ids
            .retain(|_, (_, active)| active.elapsed() < IDLE_KEEP);
    }

    /// Whether a new channel may be made.
    fn room_for_channel(&mut self) -> bool {
        if self.channel_count() >= MAX_CHANNELS {
            self.expire();
        }
        self.channel_count() < MAX_CHANNELS
    }

    pub fn is_chat(&self, conn: u64) -> bool {
        self.users.contains_key(&conn)
    }

    /// The connections of `user` in `app`.
    fn conns_of(&self, app: &str, user: &str) -> Vec<u64> {
        self.users
            .iter()
            .filter(|(_, u)| u.app == app && u.id == user)
            .map(|(c, _)| *c)
            .collect()
    }

    /// The status event `of` sends to someone who has them as a friend.
    fn status_event(u: &User, status: i32, message: Option<&Value>) -> EventMsg {
        let mut p = vec![
            (key::SENDER, Value::Str(u.id.clone())),
            (key::STATUS, Value::Int(status)),
        ];
        if let Some(m) = message {
            p.push((key::MESSAGE, m.clone()));
        }
        event(ev::STATUS_UPDATE, p)
    }

    /// Everyone in the same app who listed `user` as a friend.
    fn watchers(&self, app: &str, user: &str) -> Vec<u64> {
        self.users
            .iter()
            .filter(|(_, w)| w.app == app && w.friends.contains(user))
            .map(|(c, _)| *c)
            .collect()
    }

    fn remove_and_notify(
        ch: &mut Channel,
        conn: u64,
        users: &BTreeMap<u64, User>,
        app: &str,
        user_id: &str,
        name: &str,
        out: &mut Events,
    ) {
        if ch.subscribers.remove(&conn) && ch.publish_subscribers {
            let still_in = ch.subscribers.iter().any(|s| {
                users
                    .get(s)
                    .is_some_and(|x| x.app == app && x.id == user_id)
            });
            if !still_in {
                for s in &ch.subscribers {
                    out.push((
                        *s,
                        event(
                            ev::USER_UNSUBSCRIBED,
                            vec![
                                (key::CHANNEL, Value::Str(name.to_string())),
                                (key::USER_ID, Value::Str(user_id.to_string())),
                            ],
                        ),
                    ));
                }
            }
        }
    }

    /// The connection went away: it leaves its channels and its friends see it offline.
    pub fn gone(&mut self, conn: u64) -> Events {
        let Some(u) = self.users.remove(&conn) else {
            return vec![];
        };
        let mut out = Vec::new();
        if let Some(app_channels) = self.channels.get_mut(&u.app) {
            for (name, ch) in app_channels.iter_mut() {
                Self::remove_and_notify(ch, conn, &self.users, &u.app, &u.id, name, &mut out);
            }
        }
        self.prune_empty_channels();
        // Still online through another connection: no change for friends.
        if self.conns_of(&u.app, &u.id).is_empty() {
            for w in self.watchers(&u.app, &u.id) {
                out.push((w, Self::status_event(&u, OFFLINE, None)));
            }
        }
        out
    }

    /// Unique user ids subscribed to `ch`, in deterministic connection order.
    fn subscriber_ids(&self, ch: &Channel) -> Vec<String> {
        let mut who = Vec::new();
        for id in ch
            .subscribers
            .iter()
            .filter_map(|s| self.users.get(s))
            .map(|u| &u.id)
        {
            if !who.contains(id) {
                who.push(id.clone());
            }
        }
        who
    }
}

/// The private conversation key between two users, the same whichever one sends.
fn private_key(app: &str, a: &str, b: &str) -> (String, String, String) {
    if a <= b {
        (app.into(), a.into(), b.into())
    } else {
        (app.into(), b.into(), a.into())
    }
}

fn messages_event(channel: &str, msgs: &[&(i32, String, Value)]) -> EventMsg {
    event(
        ev::CHAT_MESSAGES,
        vec![
            (
                key::MESSAGES,
                Value::Objects(msgs.iter().map(|m| m.2.clone()).collect()),
            ),
            (
                key::SENDERS,
                Value::Strs(msgs.iter().map(|m| m.1.clone()).collect()),
            ),
            (key::CHANNEL, Value::Str(channel.into())),
            (key::MSG_ID, Value::Int(msgs.last().map_or(0, |m| m.0))),
        ],
    )
}

fn table_of(v: &Value) -> Option<&[(Value, Value)]> {
    match v {
        Value::Hashtable(t) | Value::Dict(_, t) => Some(t.as_slice()),
        _ => None,
    }
}

/// MaxSubscribers and PublishSubscribers from a Subscribe's channel properties.
fn props_of(v: &Value) -> Option<(i32, bool)> {
    let pairs = table_of(v)?;
    let get = |k: u8| {
        pairs
            .iter()
            .find(|(key, _)| key.as_u8() == Some(k))
            .map(|(_, v)| v)
    };
    Some((
        get(PROP_MAX_SUBSCRIBERS)
            .and_then(Value::as_i32)
            .unwrap_or(0),
        get(PROP_PUBLISH_SUBSCRIBERS)
            .and_then(Value::as_bool)
            .unwrap_or(false),
    ))
}

fn props_value(ch: &Channel) -> Value {
    let mut pairs = ch.props.clone();
    table_set(
        &mut pairs,
        Value::Byte(PROP_MAX_SUBSCRIBERS),
        Value::Int(ch.max_subscribers),
    );
    table_set(
        &mut pairs,
        Value::Byte(PROP_PUBLISH_SUBSCRIBERS),
        Value::Bool(ch.publish_subscribers),
    );
    Value::Dict(
        DictTy {
            key: Ty::Any,
            val: Ty::Any,
        },
        pairs,
    )
}

#[cfg(test)]
mod tests;
