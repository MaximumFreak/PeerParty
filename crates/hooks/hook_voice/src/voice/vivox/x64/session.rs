//! Session state, request handling, device list filling, and LAN voice pumping for Vivox.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use peerparty_core::{Lan, PeerId};

use crate::log;
use crate::voice::{self, RoomEvent};

use super::abi::*;
use super::math::{
    DEFAULT_COMMUNICATION, DEFAULT_SYSTEM, Props, account_name_of, account_uri, choice_of,
    distance, domain_of, fade, hello, pan, parse_hello, parse_position, position_msg, props_of,
    room_of,
};
use super::{req, request_name, take_owned_req};

/// Positions go to the room at most this often.
pub(super) const POSITION_EVERY: Duration = Duration::from_millis(100);
/// Maximum queued Vivox responses/events before oldest entries are dropped and freed.
pub(super) const MAX_QUEUE_LEN: usize = 4096;
/// A message the game took is freed this long after.
pub(super) const FREE_AFTER: Duration = Duration::from_secs(30);

pub(super) struct Account {
    pub(super) name: String,
    pub(super) display: String,
}

pub(super) struct Remote {
    pub(super) uri: String,
    pub(super) name: String,
    pub(super) position: Option<[f64; 3]>,
    pub(super) speaking: bool,
    pub(super) muted: bool,
    /// The player's own volume for them, Vivox's 0..100 (50 unchanged).
    pub(super) volume: i32,
}

pub(super) struct Session {
    pub(super) handle: String,
    pub(super) group: String,
    /// Our own participant URI in this channel.
    pub(super) me: String,
    pub(super) account: String,
    pub(super) uri: String,
    pub(super) room: String,
    pub(super) domain: String,
    pub(super) props: Option<Props>,
    pub(super) audio: bool,
    pub(super) text: bool,
    /// Vivox's -50..50, 0 unchanged.
    pub(super) volume: i32,
    pub(super) remotes: HashMap<PeerId, Remote>,
    /// Members we've introduced ourselves to.
    pub(super) greeted: HashSet<PeerId>,
    pub(super) self_speaking: bool,
    pub(super) speaker: Option<[f64; 3]>,
    pub(super) listener: Option<[f64; 3]>,
    /// The listener's facing: (at, up).
    pub(super) facing: Option<([f64; 3], [f64; 3])>,
    pub(super) position_dirty: bool,
    pub(super) position_sent: Option<Instant>,
}

#[derive(Clone, PartialEq)]
pub(super) enum Tx {
    All,
    None,
    One(String),
}

pub(super) struct State {
    pub(super) initialized: bool,
    pub(super) queue: VecDeque<Out>,
    pub(super) taken: VecDeque<(Instant, Out)>,
    pub(super) accounts: HashMap<String, Account>,
    pub(super) sessions: HashMap<String, Session>,
    pub(super) mic_muted: bool,
    pub(super) speaker_muted: bool,
    /// Vivox's 0..100, 50 unchanged.
    pub(super) speaker_level: i32,
    pub(super) tx: Tx,
    /// Account names (`.issuer.name.`) the player blocked.
    pub(super) blocked: HashSet<String>,
    /// The version of Windows' device list the game was last told of.
    pub(super) devices_seen: u64,
}

impl Default for State {
    fn default() -> State {
        State {
            initialized: false,
            queue: VecDeque::new(),
            taken: VecDeque::new(),
            accounts: HashMap::new(),
            sessions: HashMap::new(),
            mic_muted: false,
            speaker_muted: false,
            speaker_level: 50,
            tx: Tx::All,
            blocked: HashSet::new(),
            devices_seen: 0,
        }
    }
}

#[derive(Default)]
pub(super) struct PendingOps {
    pub(super) joins: Vec<String>,
    pub(super) leaves: Vec<String>,
}

pub(super) enum PendingSend {
    To {
        room: String,
        peer: PeerId,
        bytes: Vec<u8>,
    },
    All {
        room: String,
        bytes: Vec<u8>,
    },
}

pub(super) fn flush_ops(lan: Option<&Lan>, ops: PendingOps) {
    let Some(lan) = lan else { return };
    for room in ops.joins {
        voice::join(lan, &room, true, true);
    }
    for room in ops.leaves {
        voice::leave(lan, &room);
    }
}

pub(super) fn flush_sends(lan: Option<&Lan>, sends: Vec<PendingSend>) {
    let Some(lan) = lan else { return };
    for send in sends {
        match send {
            PendingSend::To { room, peer, bytes } => {
                voice::send_data_to(lan, &room, &[peer], &bytes);
            }
            PendingSend::All { room, bytes } => {
                voice::send_data(lan, &room, &bytes);
            }
        }
    }
}

impl State {
    pub(super) fn handle(
        &mut self,
        req: usize,
        kind: i32,
        dev: Option<(std::sync::Arc<voice::endpoints::Snapshot>, voice::Choice)>,
    ) -> (Vec<Out>, PendingOps) {
        let mut outs = vec![Out::response(req, kind, take_owned_req(req))];
        let mut ops = PendingOps::default();
        match kind {
            req::CONNECTOR_CREATE => {
                // SAFETY: `req` is a valid Vivox `connector_create` request struct.
                let handle = unsafe { rd_str(req, CONNECTOR_CREATE_HANDLE) };
                if let Some(first) = outs.first_mut() {
                    first
                        .str(CONNECTOR_RESP_HANDLE, &handle)
                        .str(CONNECTOR_RESP_VERSION, "peerparty");
                }
            }
            req::CONNECTOR_INITIATE_SHUTDOWN => {}
            req::ACCOUNT_ANONYMOUS_LOGIN => self.handle_login(req, &mut outs),
            req::ACCOUNT_LOGOUT => self.handle_logout(req, &mut outs, &mut ops),
            req::SESSIONGROUP_ADD_SESSION => match self.join(req, &mut ops) {
                Ok(evts) => outs.extend(evts),
                Err(code) => {
                    if let Some(first) = outs.first_mut() {
                        first.i32(RESP_RETURN_CODE, 1).i32(RESP_STATUS_CODE, code);
                    }
                }
            },
            req::SESSIONGROUP_REMOVE_SESSION => {
                // SAFETY: `req` is a valid Vivox `sessiongroup_remove_session` request struct.
                let h = unsafe { rd_str(req, REMOVE_SESSION) };
                if self.sessions.contains_key(&h) {
                    outs.extend(self.leave(&h, &mut ops));
                } else if let Some(first) = outs.first_mut() {
                    first
                        .i32(RESP_RETURN_CODE, 1)
                        .i32(RESP_STATUS_CODE, E_NO_EXIST);
                }
            }
            req::SESSION_SET_3D_POSITION => self.handle_set_3d_position(req),
            req::CONNECTOR_MUTE_LOCAL_MIC => {
                // SAFETY: `req` is a valid Vivox `connector_mute_local_mic` request struct.
                self.mic_muted = unsafe { rd_i32(req, MUTE_LEVEL) } != 0;
                log!(
                    "vivox: microphone {}",
                    if self.mic_muted { "muted" } else { "on" }
                );
                self.apply_sending();
            }
            req::CONNECTOR_MUTE_LOCAL_SPEAKER => {
                // SAFETY: `req` is a valid Vivox `connector_mute_local_speaker` request struct.
                self.speaker_muted = unsafe { rd_i32(req, MUTE_LEVEL) } != 0;
                self.apply_volumes();
            }
            req::SESSION_SET_LOCAL_RENDER_VOLUME => {
                // SAFETY: `req` is a valid Vivox `session_set_local_render_volume` request struct.
                let h = unsafe { rd_str(req, RENDER_VOLUME_SESSION) };
                // SAFETY: `req` is a valid Vivox `session_set_local_render_volume` request struct.
                let v = unsafe { rd_i32(req, RENDER_VOLUME) };
                if let Some(sess) = self.sessions.get_mut(&h) {
                    sess.volume = v.clamp(-50, 50);
                }
                self.apply_volumes();
            }
            req::AUX_SET_SPEAKER_LEVEL => {
                // SAFETY: `req` is a valid Vivox `aux_set_speaker_level` request struct.
                self.speaker_level = unsafe { rd_i32(req, LEVEL) }.clamp(0, 100);
                self.apply_volumes();
            }
            req::AUX_SET_MIC_LEVEL => {
                crate::log_gap!(
                    "vivox",
                    "microphone level (PeerParty's microphone level is automatic)"
                );
            }
            req::SESSION_SET_PARTICIPANT_MUTE_FOR_ME => self.handle_mute_for_me(req, &mut outs),
            req::SESSION_SET_PARTICIPANT_VOLUME_FOR_ME => self.handle_volume_for_me(req, &mut outs),
            req::SESSIONGROUP_SET_TX_ALL_SESSIONS => {
                self.tx = Tx::All;
                self.apply_sending();
            }
            req::SESSIONGROUP_SET_TX_NO_SESSION => {
                self.tx = Tx::None;
                self.apply_sending();
            }
            req::SESSIONGROUP_SET_TX_SESSION => {
                // SAFETY: `req` is a valid Vivox `sessiongroup_set_tx_session` request struct.
                self.tx = Tx::One(unsafe { rd_str(req, TX_SESSION) });
                self.apply_sending();
            }
            req::AUX_GET_CAPTURE_DEVICES | req::AUX_GET_RENDER_DEVICES => {
                let output = kind == req::AUX_GET_RENDER_DEVICES;
                let (snap, chosen) =
                    dev.unwrap_or_else(|| (voice::snapshot(), voice::chosen(output)));
                self.devices_seen = snap.version;
                if let Some(first) = outs.first_mut() {
                    fill_devices(first, snap.side(output), &chosen);
                }
            }
            req::AUX_SET_CAPTURE_DEVICE | req::AUX_SET_RENDER_DEVICE => {
                if let Some(first) = outs.first_mut() {
                    self.handle_set_device(req, kind == req::AUX_SET_RENDER_DEVICE, dev, first);
                }
            }
            req::ACCOUNT_CONTROL_COMMUNICATIONS => {
                if let Some(first) = outs.first_mut() {
                    self.handle_control_comms(req, first);
                }
            }
            _ => {
                crate::log::gap(
                    "vivox",
                    &format!(
                        "request {} (answered as done, nothing carried)",
                        request_name(kind)
                    ),
                );
            }
        }
        (outs, ops)
    }

    fn handle_login(&mut self, req: usize, outs: &mut Vec<Out>) {
        // SAFETY: `req` is a valid Vivox `account_anonymous_login` request struct.
        let (handle, name, display) = unsafe {
            (
                rd_str(req, LOGIN_ACCOUNT_HANDLE),
                rd_str(req, LOGIN_ACCT_NAME),
                rd_str(req, LOGIN_DISPLAYNAME),
            )
        };
        const MAX_ACCOUNTS: usize = 32;
        if self.accounts.len() >= MAX_ACCOUNTS && !self.accounts.contains_key(&handle) {
            log!("vivox: account cap ({MAX_ACCOUNTS}) reached; ignoring login for {name}");
            if let Some(first) = outs.first_mut() {
                first
                    .i32(RESP_RETURN_CODE, 1)
                    .i32(RESP_STATUS_CODE, E_INVALID_ARGUMENT);
            }
            return;
        }
        log!("vivox: logged in as {name} ({display})");
        for state in [LOGGING_IN, LOGGED_IN] {
            let mut e = Out::event(evt::ACCOUNT_LOGIN_STATE_CHANGE);
            e.i32(LOGIN_EVT_STATE, state)
                .str(LOGIN_EVT_ACCOUNT, &handle);
            outs.push(e);
        }
        let mut c = Out::event(evt::CONNECTION_STATE_CHANGED);
        c.i32(CONNECTION_EVT_STATE, CONNECTION_CONNECTED)
            .str(CONNECTION_EVT_ACCOUNT, &handle);
        outs.push(c);
        self.accounts.insert(handle, Account { name, display });
    }

    fn handle_logout(&mut self, req: usize, outs: &mut Vec<Out>, ops: &mut PendingOps) {
        // SAFETY: `req` is a valid Vivox `account_logout` request struct.
        let handle = unsafe { rd_str(req, LOGOUT_ACCOUNT_HANDLE) };
        let mut e = Out::event(evt::ACCOUNT_LOGIN_STATE_CHANGE);
        e.i32(LOGIN_EVT_STATE, LOGGING_OUT)
            .str(LOGIN_EVT_ACCOUNT, &handle);
        outs.push(e);
        let mine: Vec<String> = self
            .sessions
            .iter()
            .filter(|(_, v)| v.account == handle)
            .map(|(k, _)| k.clone())
            .collect();
        for h in mine {
            outs.extend(self.leave(&h, ops));
        }
        let mut e = Out::event(evt::ACCOUNT_LOGIN_STATE_CHANGE);
        e.i32(LOGIN_EVT_STATE, LOGGED_OUT)
            .str(LOGIN_EVT_ACCOUNT, &handle);
        outs.push(e);
        self.accounts.remove(&handle);
        log!("vivox: logged out");
    }

    fn handle_set_3d_position(&mut self, req: usize) {
        // SAFETY: `req` is a valid Vivox `session_set_3d_position` request struct.
        let (h, speaker, listener, facing) = unsafe {
            (
                rd_str(req, POS_SESSION),
                rd_vec3(req, POS_SPEAKER),
                rd_vec3(req, POS_LISTENER),
                (rd_vec3(req, POS_LISTENER_AT), rd_vec3(req, POS_LISTENER_UP)),
            )
        };
        if let Some(sess) = self.sessions.get_mut(&h) {
            if speaker.iter().all(|v| v.is_finite()) {
                if sess.speaker != Some(speaker) {
                    sess.position_dirty = true;
                }
                sess.speaker = Some(speaker);
            }
            if listener.iter().all(|v| v.is_finite()) {
                sess.listener = Some(listener);
            }
            if facing.0.iter().all(|v| v.is_finite()) && facing.1.iter().all(|v| v.is_finite()) {
                sess.facing = Some(facing);
            }
            for &p in sess.remotes.keys() {
                sess.apply_gain(p);
            }
        }
    }

    fn handle_mute_for_me(&mut self, req: usize, outs: &mut Vec<Out>) {
        // SAFETY: `req` is a valid Vivox `session_set_participant_mute_for_me` request struct.
        let (h, uri, mute) = unsafe {
            (
                rd_str(req, MUTE_FOR_ME_SESSION),
                rd_str(req, MUTE_FOR_ME_URI),
                rd_i32(req, MUTE_FOR_ME_MUTE) != 0,
            )
        };
        let found = self.sessions.get_mut(&h).and_then(|sess| {
            let p = sess
                .remotes
                .iter_mut()
                .find(|(_, r)| r.uri == uri)
                .map(|(p, r)| {
                    r.muted = mute;
                    *p
                })?;
            voice::set_receiving(&sess.room, Some(p), !mute);
            outs.push(sess.updated(Some(p)));
            Some(p)
        });
        crate::log::throttled_key(("vivox mute for me", &uri), 20, |n| match found {
            Some(_) => log!(
                "vivox: the game {} {uri} for this player n={n}",
                if mute { "muted" } else { "unmuted" }
            ),
            None => log!(
                "vivox: the game {} {uri}, who isn't in that channel n={n}",
                if mute { "muted" } else { "unmuted" }
            ),
        });
    }

    fn handle_volume_for_me(&mut self, req: usize, outs: &mut Vec<Out>) {
        // SAFETY: `req` is a valid Vivox `session_set_participant_volume_for_me` request struct.
        let (h, uri, v) = unsafe {
            (
                rd_str(req, VOLUME_FOR_ME_SESSION),
                rd_str(req, VOLUME_FOR_ME_URI),
                rd_i32(req, VOLUME_FOR_ME_VOLUME).clamp(0, 100),
            )
        };
        if let Some(sess) = self.sessions.get_mut(&h) {
            let found = sess
                .remotes
                .iter_mut()
                .find(|(_, r)| r.uri == uri)
                .map(|(p, r)| {
                    r.volume = v;
                    *p
                });
            if let Some(p) = found {
                sess.apply_gain(p);
                outs.push(sess.updated(Some(p)));
            }
        }
        crate::log::throttled_key(("vivox volume for me", &uri), 20, |n| {
            log!("vivox: the game set {uri} to volume {v} (50 unchanged) for this player n={n}");
        });
    }

    fn handle_set_device(
        &mut self,
        req: usize,
        output: bool,
        dev: Option<(std::sync::Arc<voice::endpoints::Snapshot>, voice::Choice)>,
        resp: &mut Out,
    ) {
        let (snap, choice) = dev.unwrap_or_else(|| {
            // SAFETY: `req` is a valid Vivox `aux_set_{capture,render}_device` request struct.
            let c = choice_of(&unsafe { rd_str(req, DEVICE_SPECIFIER) });
            let s = voice::snapshot();
            voice::choose_device(output, c.clone());
            (s, c)
        });
        let side = snap.side(output);
        if let voice::Choice::Device(id) = &choice
            && side.get(id).is_none()
        {
            log!(
                "vivox: the game chose a device Windows doesn't have now ('{id}'); the default communications device plays until it's back"
            );
        }
        let open = side
            .effective(&choice)
            .map(|e| e.id.clone())
            .unwrap_or_default();
        resp.str(SET_DEVICE_RESP_OPEN, &open);
    }

    fn handle_control_comms(&mut self, req: usize, resp: &mut Out) {
        // SAFETY: `req` is a valid Vivox `account_control_communications` request struct.
        let (op, uris) = unsafe { (rd_i32(req, COMMS_OPERATION), rd_str(req, COMMS_USER_URIS)) };
        let names: Vec<String> = uris
            .split('\n')
            .map(|u| account_name_of(u.trim()))
            .filter(|n| !n.is_empty())
            .collect();
        let answer = match op {
            COMMS_BLOCK | COMMS_UNBLOCK => {
                const MAX_BLOCKED: usize = 256;
                for n in &names {
                    if op == COMMS_BLOCK {
                        if self.blocked.len() < MAX_BLOCKED || self.blocked.contains(n) {
                            self.blocked.insert(n.clone());
                        } else {
                            log!(
                                "vivox: blocked cap ({MAX_BLOCKED}) reached; ignoring block for {n}"
                            );
                        }
                    } else {
                        self.blocked.remove(n);
                    }
                }
                self.blocked_uris()
            }
            COMMS_LIST => self.blocked_uris(),
            COMMS_CLEAR => {
                let all = self.blocked_uris();
                self.blocked.clear();
                all
            }
            _ => String::new(),
        };
        self.apply_blocks();
        resp.str(COMMS_RESP_BLOCKED_URIS, &answer);
    }

    fn join(&mut self, req: usize, ops: &mut PendingOps) -> Result<Vec<Out>, i32> {
        // SAFETY: `req` is a valid Vivox `sessiongroup_add_session` request struct.
        let (group, uri, handle, account, audio, text) = unsafe {
            (
                rd_str(req, ADD_GROUP),
                rd_str(req, ADD_URI),
                rd_str(req, ADD_SESSION),
                rd_str(req, ADD_ACCOUNT),
                rd_i32(req, ADD_CONNECT_AUDIO) != 0,
                rd_i32(req, ADD_CONNECT_TEXT) != 0,
            )
        };
        let Some(acct) = self.accounts.get(&account) else {
            log!("vivox: a channel join for account '{account}', which isn't logged in");
            return Err(E_NO_EXIST);
        };
        const MAX_SESSIONS: usize = 32;
        if self.sessions.len() >= MAX_SESSIONS && !self.sessions.contains_key(&handle) {
            log!("vivox: session cap ({MAX_SESSIONS}) reached; ignoring join for {uri}");
            return Err(E_INVALID_ARGUMENT);
        }
        let domain = domain_of(&uri).to_string();
        let self_uri = account_uri(&acct.name, &domain);
        let room = room_of(&uri);
        let props = props_of(&uri);
        log!(
            "vivox: joined channel {uri} as {self_uri} (audio={audio} text={text}{})",
            props
                .map(|p| format!(
                    ", positional: audible {} m, full volume within {} m, fade model {}",
                    p.audible, p.conversational, p.model
                ))
                .unwrap_or_default()
        );
        if audio {
            ops.joins.push(room.clone());
            // Copies already in the room: they answer our join and are greeted then.
        }
        let sess = Session {
            handle: handle.clone(),
            group: group.clone(),
            me: self_uri.clone(),
            account,
            uri: uri.clone(),
            room,
            domain,
            props,
            audio,
            text,
            volume: 0,
            remotes: HashMap::new(),
            greeted: HashSet::new(),
            self_speaking: false,
            speaker: None,
            listener: None,
            facing: None,
            position_dirty: false,
            position_sent: None,
        };
        let mut outs = Vec::new();
        if audio {
            for state in [MEDIA_CONNECTING, MEDIA_CONNECTED] {
                let mut e = Out::event(evt::MEDIA_STREAM_UPDATED);
                e.str(EVT_GROUP, &group)
                    .str(EVT_SESSION, &handle)
                    .i32(MEDIA_EVT_STATE, state);
                outs.push(e);
            }
        }
        if text {
            let mut e = Out::event(evt::TEXT_STREAM_UPDATED);
            e.str(EVT_GROUP, &group)
                .str(EVT_SESSION, &handle)
                .i32(TEXT_EVT_ENABLED, 1)
                .i32(TEXT_EVT_STATE, TEXT_CONNECTED);
            outs.push(e);
        }
        let mut me = Out::event(evt::PARTICIPANT_ADDED);
        me.str(EVT_GROUP, &group)
            .str(EVT_SESSION, &handle)
            .str(PART_URI, &self_uri)
            .str(PART_ADDED_ACCOUNT, &acct.name)
            .str(PART_ADDED_DISPLAY_NAME, &acct.display)
            .str(PART_ADDED_DISPLAYNAME, &acct.display)
            .i32(PART_ADDED_CURRENT_USER, 1);
        outs.push(me);
        if let Some(old) = self.sessions.insert(handle.clone(), sess)
            && !self.sessions.values().any(|o| o.room == old.room)
        {
            ops.leaves.push(old.room);
        }
        if let Some(sess) = self.sessions.get(&handle) {
            outs.push(sess.updated(None));
        }
        self.apply_sending();
        self.apply_volumes();
        Ok(outs)
    }

    fn leave(&mut self, handle: &str, ops: &mut PendingOps) -> Vec<Out> {
        let Some(sess) = self.sessions.remove(handle) else {
            return vec![];
        };
        // Two channels can be one room (a positional one and its plain twin): the room
        // stays while another session is in it.
        if !self.sessions.values().any(|o| o.room == sess.room) {
            ops.leaves.push(sess.room.clone());
        }
        self.apply_sending();
        self.apply_volumes();
        log!("vivox: left channel {}", sess.uri);
        let mut outs = Vec::new();
        for r in sess.remotes.values() {
            outs.push(sess.removed(&r.uri, &r.name, false));
        }
        let name = self
            .accounts
            .get(&sess.account)
            .map(|a| a.name.clone())
            .unwrap_or_default();
        outs.push(sess.removed(&sess.me, &name, true));
        if sess.audio {
            for state in [MEDIA_DISCONNECTING, MEDIA_DISCONNECTED] {
                let mut e = Out::event(evt::MEDIA_STREAM_UPDATED);
                e.str(EVT_GROUP, &sess.group)
                    .str(EVT_SESSION, handle)
                    .i32(MEDIA_EVT_STATE, state);
                outs.push(e);
            }
        }
        if sess.text {
            let mut e = Out::event(evt::TEXT_STREAM_UPDATED);
            e.str(EVT_GROUP, &sess.group)
                .str(EVT_SESSION, handle)
                .i32(TEXT_EVT_STATE, TEXT_DISCONNECTED);
            outs.push(e);
        }
        let mut e = Out::event(evt::SESSION_REMOVED);
        e.str(EVT_GROUP, &sess.group)
            .str(EVT_SESSION, handle)
            .str(REMOVED_EVT_URI, &sess.uri);
        outs.push(e);
        outs
    }

    pub(super) fn blocked_uris(&self) -> String {
        let domain = self
            .sessions
            .values()
            .next()
            .map(|s| s.domain.clone())
            .unwrap_or_default();
        self.blocked
            .iter()
            .map(|n| account_uri(n, &domain))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Our audio goes to the channels transmission is set to, unless muted.
    fn apply_sending(&self) {
        let mut by_room: HashMap<&str, bool> = HashMap::new();
        for (h, sess) in &self.sessions {
            let tx = match &self.tx {
                Tx::All => true,
                Tx::None => false,
                Tx::One(one) => one == h,
            };
            let entry = by_room.entry(sess.room.as_str()).or_insert(false);
            *entry |= tx && !self.mic_muted;
        }
        for (room, on) in by_room {
            voice::set_sending(room, on);
        }
    }

    fn apply_volumes(&self) {
        for sess in self.sessions.values() {
            let factor = if self.speaker_muted {
                0.0
            } else {
                (sess.volume + 50) as f32 / 50.0 * self.speaker_level as f32 / 50.0
            };
            voice::set_volume(&sess.room, None, factor * 50.0);
        }
    }

    fn apply_blocks(&self) {
        for sess in self.sessions.values() {
            for (p, r) in &sess.remotes {
                voice::set_blocked(
                    &sess.room,
                    *p,
                    self.blocked.contains(&account_name_of(&r.name)),
                );
            }
        }
    }
}

/// A device list response: Vivox's two default entries, then Windows' devices; the
/// current entry is the choice, the effective one the device it comes to.
pub(super) fn fill_devices(o: &mut Out, side: &voice::Side, chosen: &voice::Choice) {
    let mut entries = vec![
        (
            DEFAULT_SYSTEM.to_string(),
            DEFAULT_SYSTEM.to_string(),
            DEVICE_DEFAULT_SYSTEM,
        ),
        (
            DEFAULT_COMMUNICATION.to_string(),
            DEFAULT_COMMUNICATION.to_string(),
            DEVICE_DEFAULT_COMMUNICATION,
        ),
    ];
    entries.extend(
        side.list
            .iter()
            .map(|e| (e.id.clone(), e.name.clone(), DEVICE_SPECIFIC)),
    );
    let devs: Vec<usize> = entries
        .iter()
        .map(|(id, name, ty)| {
            let (d, i, n) = (heap_alloc(DEVICE_SIZE), heap_str(id), heap_str(name));
            if d != 0 {
                // SAFETY: `d` is a newly allocated zeroed `DEVICE_SIZE`-byte `vx_device_t` struct.
                unsafe {
                    wr_ptr(d, DEVICE_ID, i);
                    wr_ptr(d, DEVICE_NAME, n);
                    wr_i32(d, DEVICE_TYPE, *ty);
                }
            }
            o.owned.extend([d, i, n]);
            d
        })
        .collect();
    let list = heap_alloc(8 * devs.len());
    if list != 0 {
        for (i, d) in devs.iter().enumerate() {
            // SAFETY: `list` is allocated for `devs.len()` 8-byte pointers and `i < devs.len()`.
            unsafe { wr_ptr(list, i * 8, *d) };
        }
    }
    o.owned.push(list);
    // A device's own entry, or the default entry `fallback`.
    let dev_at = |i: usize| devs.get(i).copied().unwrap_or(0);
    let find = |id: Option<&str>, fallback: usize| {
        id.and_then(|id| {
            entries
                .iter()
                .position(|e| e.2 == DEVICE_SPECIFIC && e.0 == id)
        })
        .map_or_else(|| dev_at(fallback), dev_at)
    };
    let current = match chosen {
        voice::Choice::System => dev_at(0),
        voice::Choice::Communications => dev_at(1),
        voice::Choice::Device(id) => find(Some(id), 1),
    };
    o.i32(DEVICES_COUNT, devs.len() as i32)
        .ptr(DEVICES_LIST, list)
        .ptr(DEVICES_CURRENT, current)
        .ptr(
            DEVICES_EFFECTIVE,
            find(side.effective(chosen).map(|e| e.id.as_str()), 1),
        )
        .ptr(DEVICES_DEFAULT, find(side.system.as_deref(), 0))
        .ptr(
            DEVICES_DEFAULT_COMMUNICATION,
            find(side.communications.as_deref(), 1),
        );
}

impl Session {
    /// A participant's state (`None`: our own).
    fn updated(&self, peer: Option<PeerId>) -> Out {
        let (uri, speaking, muted, volume, current) = match peer.and_then(|p| self.remotes.get(&p))
        {
            Some(r) => (r.uri.as_str(), r.speaking, r.muted, r.volume, 0),
            None => (self.me.as_str(), self.self_speaking, false, 50, 1),
        };
        let mut e = Out::event(evt::PARTICIPANT_UPDATED);
        e.str(EVT_GROUP, &self.group)
            .str(EVT_SESSION, &self.handle)
            .str(PART_URI, uri)
            .i32(PART_UPDATED_SPEAKING, speaking as i32)
            .i32(PART_UPDATED_VOLUME, volume)
            .f64(PART_UPDATED_ENERGY, if speaking { 0.5 } else { 0.0 })
            .i32(
                PART_UPDATED_ACTIVE_MEDIA,
                (self.audio as i32) | (self.text as i32) << 1,
            )
            .i32(PART_UPDATED_MUTED_FOR_ME, muted as i32)
            .i32(PART_UPDATED_CURRENT_USER, current);
        e
    }

    fn removed(&self, uri: &str, name: &str, current: bool) -> Out {
        let mut e = Out::event(evt::PARTICIPANT_REMOVED);
        e.str(EVT_GROUP, &self.group)
            .str(EVT_SESSION, &self.handle)
            .str(PART_URI, uri)
            .str(PART_REMOVED_ACCOUNT, name)
            .i32(PART_REMOVED_CURRENT_USER, current as i32);
        e
    }

    /// A speaker's volume and place from where they are and where we listen, times the
    /// player's own volume for them.
    fn apply_gain(&self, peer: PeerId) {
        let remote = self.remotes.get(&peer);
        let (g, p) = match (self.props, self.listener, remote.and_then(|r| r.position)) {
            (Some(props), Some(l), Some(s)) => {
                let d = distance(l, s);
                let g = fade(&props, d);
                let p = self.facing.map_or(0.0, |(at, up)| pan(l, at, up, s));
                crate::log::throttled_key(("vivox gain", &peer), 4, |n| {
                    log!(
                        "vivox: {peer} is {d:.1} away in {}: volume {:.0}%, pan {p:+.2} n={n}",
                        self.uri,
                        g * 100.0
                    );
                });
                (g, p)
            }
            _ => (1.0, 0.0),
        };
        let mine = remote.map_or(50, |r| r.volume) as f32 / 50.0;
        voice::set_volume(&self.room, Some(peer), g as f32 * mine * 50.0);
        voice::set_pan(&self.room, peer, p as f32);
    }
}

// ---- the LAN side, from the game's polling ----

pub(super) fn pump(s: &mut State) -> Vec<PendingSend> {
    s.prune_taken(Instant::now());
    // Windows' devices changed since the game last listed them: Unity lists them again.
    let devices = voice::devices_version();
    if s.devices_seen != 0 && devices != s.devices_seen {
        s.devices_seen = devices;
        log!("vivox: sound devices changed; the game is told");
        s.push_queue(Out::event(evt::AUDIO_DEVICE_HOT_SWAP));
    }
    // Borrowed, not copied: this runs every time the game polls for a message.
    let (sessions, accounts, blocked) = (&mut s.sessions, &s.accounts, &s.blocked);
    if sessions.is_empty() {
        return Vec::new();
    }
    let mut single_events = None;
    let mut room_events: HashMap<String, Vec<RoomEvent>> = HashMap::new();
    if sessions.len() == 1 {
        if let Some(sess) = sessions.values().next() {
            single_events = Some(voice::take(&sess.room));
        }
    } else {
        // Drain each unique voice room once so multiple sessions sharing a room all see its events.
        for sess in sessions.values() {
            room_events
                .entry(sess.room.clone())
                .or_insert_with(|| voice::take(&sess.room));
        }
    }
    let mut outs = Vec::new();
    let mut sends = Vec::new();
    for (h, sess) in sessions.iter_mut() {
        let Some(acct) = accounts
            .get(&sess.account)
            .map(|a| (a.name.as_str(), a.display.as_str()))
        else {
            continue;
        };
        let events = single_events
            .as_deref()
            .or_else(|| room_events.get(&sess.room).map(Vec::as_slice))
            .unwrap_or(&[]);
        for ev in events {
            match ev {
                RoomEvent::Joined(p) => {
                    greet(sess, *p, acct, &mut sends);
                }
                RoomEvent::Left(p) => {
                    sess.greeted.remove(p);
                    if let Some(r) = sess.remotes.remove(p) {
                        log!("vivox: {} left channel {}", r.uri, sess.uri);
                        outs.push(sess.removed(&r.uri, &r.name, false));
                    }
                }
                RoomEvent::Data(p, bytes) => {
                    if let Some((name, display)) = parse_hello(bytes) {
                        if !sess.greeted.contains(p) {
                            greet(sess, *p, acct, &mut sends);
                        }
                        if sess.remotes.contains_key(p) {
                            continue;
                        }
                        let uri = account_uri(&name, &sess.domain);
                        log!("vivox: {uri} ({display}) is in channel {}", sess.uri);
                        let mut e = Out::event(evt::PARTICIPANT_ADDED);
                        e.str(EVT_GROUP, &sess.group)
                            .str(EVT_SESSION, h)
                            .str(PART_URI, &uri)
                            .str(PART_ADDED_ACCOUNT, &name)
                            .str(PART_ADDED_DISPLAY_NAME, &display)
                            .str(PART_ADDED_DISPLAYNAME, &display)
                            .i32(PART_ADDED_CURRENT_USER, 0);
                        outs.push(e);
                        voice::set_blocked(
                            &sess.room,
                            *p,
                            blocked.contains(&account_name_of(&name)),
                        );
                        sess.remotes.insert(
                            *p,
                            Remote {
                                uri,
                                name,
                                position: None,
                                speaking: false,
                                muted: false,
                                volume: 50,
                            },
                        );
                        sess.apply_gain(*p);
                        outs.push(sess.updated(Some(*p)));
                    } else if let Some(pos) = parse_position(bytes)
                        && let Some(r) = sess.remotes.get_mut(p)
                    {
                        r.position = Some(pos);
                        sess.apply_gain(*p);
                    }
                }
                RoomEvent::Speaking(p, on) => {
                    if let Some(r) = sess.remotes.get_mut(p)
                        && r.speaking != *on
                    {
                        r.speaking = *on;
                        if *on {
                            crate::log::throttled_key(("vivox speaking", p), 5, |n| {
                                log!(
                                    "vivox: hearing {} in {}{} n={n}",
                                    r.uri,
                                    sess.uri,
                                    if r.muted {
                                        " (muted for this player)"
                                    } else {
                                        ""
                                    }
                                );
                            });
                        }
                        outs.push(sess.updated(Some(*p)));
                    }
                }
                RoomEvent::Audio(..) => {}
            }
        }
        let talking = voice::talking(&sess.room);
        if talking != sess.self_speaking {
            sess.self_speaking = talking;
            if talking {
                crate::log::throttled_key(("vivox talking", &h), 5, |n| {
                    log!("vivox: this player is talking in {} n={n}", sess.uri);
                });
            }
            outs.push(sess.updated(None));
        }
        if sess.position_dirty
            && sess
                .position_sent
                .is_none_or(|t| t.elapsed() >= POSITION_EVERY)
        {
            if let Some(pos) = sess.speaker {
                sends.push(PendingSend::All {
                    room: sess.room.clone(),
                    bytes: position_msg(pos),
                });
            }
            sess.position_dirty = false;
            sess.position_sent = Some(Instant::now());
        }
    }
    s.extend_queue(outs);
    sends
}

/// Tells a room member who we are, and where.
fn greet(sess: &mut Session, peer: PeerId, acct: (&str, &str), sends: &mut Vec<PendingSend>) {
    sends.push(PendingSend::To {
        room: sess.room.clone(),
        peer,
        bytes: hello(acct.0, acct.1),
    });
    if let Some(pos) = sess.speaker {
        sends.push(PendingSend::To {
            room: sess.room.clone(),
            peer,
            bytes: position_msg(pos),
        });
    }
    sess.greeted.insert(peer);
}
