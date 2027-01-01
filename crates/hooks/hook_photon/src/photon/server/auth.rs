use super::super::crypto::Dh;
use super::super::enet;
use super::super::message::parse_hello;
use super::*;
use crate::util::crypto::Aes;
use peerparty_core::redact::RedactedLanAddr;

impl Server {
    // ------------------------------------------------------------ messages

    pub(super) fn on_message(&mut self, id: u64, d: enet::Delivery, now: i64) {
        let Some(c) = self.conns.get(&id) else { return };
        if c.kill_at.is_some() {
            return;
        }
        let Some(proto) = c.proto else {
            return self.on_hello(id, &d, now);
        };
        let (msg, encrypted) = match proto.decode(&d.payload, c.aes.as_ref()) {
            Ok(m) => m,
            Err(e) => {
                let s = format!(
                    "photon: unreadable message from {}: {e}",
                    RedactedLanAddr::new(c.addr)
                );
                return self.log(&s);
            }
        };
        match msg {
            Msg::Request(req) => self.on_op(id, req, d.channel, d.reliable, encrypted, now),
            Msg::InternalRequest(req) => self.on_internal(id, req, d.channel),
            _ => {}
        }
    }

    pub(super) fn on_hello(&mut self, id: u64, d: &enet::Delivery, now: i64) {
        let Some(addr) = self.conns.get(&id).map(|c| RedactedLanAddr::new(c.addr)) else {
            return;
        };
        let hello = match parse_hello(&d.payload) {
            Ok(h) => h,
            Err(e) => {
                self.log(&format!("photon: {addr} didn't start with an Init ({e})"));
                if let Some(c) = self.conns.get_mut(&id) {
                    c.kill_at = Some(now);
                }
                return;
            }
        };
        let Some(proto) = Proto::from_version(hello.init.proto_major, hello.init.proto_minor)
        else {
            self.log(&format!(
                "photon: {addr} wants protocol {}.{}, which isn't supported",
                hello.init.proto_major, hello.init.proto_minor
            ));
            if let Some(c) = self.conns.get_mut(&id) {
                c.kill_at = Some(now);
            }
            return;
        };
        let Some(c) = self.conns.get_mut(&id) else {
            return;
        };
        let sock = c.sock;
        let role = c.role();
        c.proto = Some(proto);
        c.init_app = hello.init.app_id.clone();
        let v = hello.init.version;
        let s = format!(
            "photon: {} client {addr} connected (app '{}', {}, sdk {} v{}.{}.{}.{}{})",
            c.role().label(),
            hello.init.app_id,
            proto.name(),
            hello.init.sdk,
            v[0],
            v[1],
            v[2],
            v[3],
            if hello.token.is_some() {
                ", token init"
            } else {
                ""
            }
        );
        self.log(&s);
        // If this UDP connection's token negotiated datagram encryption, switch the
        // ENet peer over before queuing InitResponse so InitResponse and everything
        // after it go out encrypted (matching EnetPeer's VerifyConnect -> Init flow).
        if role != Role::Name
            && !is_tcp(sock)
            && let Some(token) = hello.token.as_deref()
            && let Some(Persist {
                encryption:
                    Some(Encryption::Datagram {
                        enc,
                        hmac,
                        random_seq,
                    }),
                ..
            }) = self.tokens.get(token)
        {
            let (enc, hmac, random_seq) = (*enc, *hmac, *random_seq);
            if let Some(c) = self.conns.get_mut(&id) {
                c.enet.enable_datagram_encryption(enc, hmac, random_seq);
            }
        }
        self.send(id, &Msg::InitResponse, d.channel, true, false);
        if let Some(token) = hello.token {
            // The AuthOnce modes carry the token in the Init; answer as if it came
            // in an AuthenticateOnce request (Luxon `HandleHTTPRequest`).
            let req = Request {
                code: op::AUTHENTICATE_ONCE,
                params: vec![(key::TOKEN, Value::Str(token))],
            };
            self.on_op(id, req, 0, true, false, now);
        }
    }

    /// Luxon `HandleInternalOperationRequest`: key exchange (0) and ping (1).
    pub(super) fn on_internal(&mut self, id: u64, req: Request, channel: u8) {
        if channel != 0 {
            return;
        }
        let r = match req.code {
            0 => match param(&req.params, 1).and_then(Value::as_bytes) {
                None => resp(0, 2, Some("missing client public key param 1"), vec![]),
                Some(client_pub) => {
                    let dh = Dh::new();
                    match dh.derive(client_pub) {
                        None => resp(0, 3, Some("bad client public key"), vec![]),
                        Some(key) => {
                            let Some(c) = self.conns.get_mut(&id) else {
                                return;
                            };
                            let Some(p) = c.proto else { return };
                            let r = resp(0, 0, None, vec![(1, Value::Bytes(dh.public.clone()))]);
                            let addr = RedactedLanAddr::new(c.addr);
                            // Answer in the clear, then switch the key on.
                            if let Ok(b) = p.encode(&Msg::InternalResponse(r), None) {
                                c.enet.send(0, &b, true, false);
                                c.aes = Some(Aes::new(&key));
                                self.log(&format!("photon: encryption established with {addr}"));
                            }
                            return;
                        }
                    }
                }
            },
            1 => {
                let ts = param(&req.params, 1).cloned().unwrap_or(Value::Int(0));
                let ms = peerparty_hook_rt::util::time::unix_ms();
                resp(1, 0, None, vec![(1, ts), (2, Value::Int(ms as i32))])
            }
            other => resp(
                other,
                err::OPERATION_INVALID,
                Some(&format!("Unsupported internal operation {other}")),
                vec![],
            ),
        };
        self.send(id, &Msg::InternalResponse(r), 0, true, false);
    }

    pub(super) fn on_op(
        &mut self,
        id: u64,
        req: Request,
        channel: u8,
        reliable: bool,
        encrypted: bool,
        now: i64,
    ) {
        let Some(c) = self.conns.get(&id) else { return };
        let role = c.role();
        if trace() && req.code != op::RAISE_EVENT {
            use std::fmt::Write as _;
            let addr = RedactedLanAddr::new(c.addr);
            let mut msg = format!(
                "photon-trace {} {addr} op {} channel {channel} keys [",
                role.label(),
                req.code
            );
            for (i, (k, _)) in req.params.iter().enumerate() {
                if i > 0 {
                    msg.push(',');
                }
                let _ = write!(msg, "{k}");
            }
            msg.push(']');
            self.log(&msg);
        }
        let authed = c.token.is_some();
        if !authed {
            if channel == 0 {
                match (req.code, role) {
                    (op::AUTHENTICATE | op::AUTHENTICATE_ONCE, _) => {
                        return self.on_auth(id, req, encrypted, now);
                    }
                    (op::GET_REGIONS, Role::Name) => return self.on_get_regions(id),
                    _ => {}
                }
            }
        } else if role == Role::Game && req.code == op::RAISE_EVENT {
            return self.on_raise_event(id, req, channel, reliable, now);
        } else if self.chat.is_chat(id)
            && req.code != op::AUTHENTICATE
            && req.code != op::AUTHENTICATE_ONCE
        {
            return self.on_chat(id, &req, channel);
        } else if channel == 0 {
            match (role, req.code) {
                (Role::Master, op::JOIN_LOBBY) => return self.on_join_lobby(id, &req),
                (Role::Master, op::LEAVE_LOBBY) => return self.on_leave_lobby(id),
                (Role::Master, op::LOBBY_STATS) => return self.on_lobby_stats(id, &req),
                (Role::Master, op::CREATE_GAME | op::JOIN_GAME | op::JOIN_RANDOM_GAME) => {
                    return self.on_matchmaking(id, &req, now);
                }
                (Role::Master, op::FIND_FRIENDS) => return self.on_find_friends(id, &req),
                (Role::Master, op::GET_GAME_LIST) => return self.on_get_game_list(id, &req),
                (Role::Master | Role::Game, op::WEB_RPC) => return self.on_web_rpc(id, &req),
                (Role::Master | Role::Game, op::SETTINGS) => {
                    self.respond(id, resp(op::SETTINGS, err::OK, None, vec![]), 0, false);
                    if role == Role::Master
                        && param(&req.params, key::LOBBY_STATS).and_then(Value::as_bool)
                            == Some(true)
                    {
                        let app = self
                            .conns
                            .get(&id)
                            .and_then(|c| c.app.clone())
                            .unwrap_or_default();
                        let stats = self.lobby_stats(&app, |_, _| true);
                        self.send(
                            id,
                            &Msg::Event(EventMsg {
                                code: ev::LOBBY_STATS,
                                params: stats,
                            }),
                            0,
                            false,
                            false,
                        );
                    }
                    return;
                }
                (Role::Game, op::JOIN | op::CREATE_GAME | op::JOIN_GAME) => {
                    return self.on_gs_join(id, &req, now);
                }
                (Role::Game, op::LEAVE) => return self.on_leave(id, &req, now),
                (Role::Game, op::SET_PROPERTIES) => return self.on_set_properties(id, &req),
                (Role::Game, op::GET_PROPERTIES) => return self.on_get_properties(id, &req),
                (Role::Game, op::CHANGE_GROUPS) => return self.on_change_groups(id, &req),
                _ => {}
            }
        }
        // Luxon `HandlerBase::HandleOperationRequest`: only channel 0 gets answers.
        if channel != 0 {
            return;
        }
        let r = if authed && (req.code == op::AUTHENTICATE || req.code == op::AUTHENTICATE_ONCE) {
            resp(
                req.code,
                err::NOT_ALLOWED,
                Some("Already authenticated"),
                vec![],
            )
        } else {
            if let Some(c) = self.conns.get(&id) {
                let addr = RedactedLanAddr::new(c.addr);
                self.log(&format!(
                    "photon: {} {addr} sent unsupported operation {}",
                    role.label(),
                    req.code
                ));
            }
            resp(
                req.code,
                err::OPERATION_INVALID,
                Some(&format!("Unsupported operation {}", req.code)),
                vec![],
            )
        };
        self.respond(id, r, 0, false);
    }

    /// A Photon Chat operation (chat.rs): its events, then the response.
    pub(super) fn on_chat(&mut self, id: u64, req: &Request, channel: u8) {
        let (ret, events) = self.chat.op(id, req);
        for (to, e) in events {
            self.send(to, &Msg::Event(e), 0, true, false);
        }
        if ret == err::OPERATION_INVALID
            && let Some(c) = self.conns.get(&id)
        {
            let addr = RedactedLanAddr::new(c.addr);
            self.log(&format!(
                "photon: chat client {addr} sent unsupported operation {}",
                req.code
            ));
        }
        if channel == 0 {
            self.respond(id, resp(req.code, ret, None, vec![]), 0, false);
        }
    }

    pub(super) fn on_web_rpc(&mut self, id: u64, req: &Request) {
        let Some(addr) = self.conns.get(&id).map(|c| RedactedLanAddr::new(c.addr)) else {
            return;
        };
        let uri = param(&req.params, key::URI_PATH)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        self.web_rpc_logs = self.web_rpc_logs.saturating_add(1);
        if self.web_rpc_logs <= 16 || self.web_rpc_logs.is_power_of_two() {
            self.log(&format!("photon: WebRpc '{uri}' from {addr}"));
        }
        let r = resp(
            op::WEB_RPC,
            err::OK,
            None,
            vec![
                (key::URI_PATH, Value::Str(uri)),
                (key::WEB_RPC_RETURN_CODE, Value::Byte(0)),
                (key::WEB_RPC_RETURN_MESSAGE, Value::Str(String::new())),
                (
                    key::WEB_RPC_PARAMETERS,
                    Value::Dict(
                        DictTy {
                            key: Ty::Str,
                            val: Ty::Any,
                        },
                        vec![],
                    ),
                ),
            ],
        );
        self.respond(id, r, 0, false);
    }

    pub(super) fn on_get_regions(&mut self, id: u64) {
        let Some(c) = self.conns.get(&id) else {
            return;
        };
        let addr = self.address(c, Role::Master);
        let r = resp(
            op::GET_REGIONS,
            err::OK,
            None,
            vec![
                (
                    key::REGION,
                    Value::Strs(REGIONS.iter().map(|s| s.to_string()).collect()),
                ),
                (key::ADDRESS, Value::Strs(vec![addr; REGIONS.len()])),
            ],
        );
        self.respond(id, r, 0, false);
    }

    pub(super) fn refuse(
        &mut self,
        id: u64,
        code: u8,
        ret: i16,
        why: &str,
        encrypted: bool,
        now: i64,
    ) {
        self.respond(id, resp(code, ret, Some(why), vec![]), 0, encrypted);
        self.kill_later(id, now);
    }

    /// Luxon `authenticate`, accepting every client, with the user id they asked for or a
    /// random one. Tokens carry the user and room between servers.
    pub(super) fn on_auth(&mut self, id: u64, req: Request, encrypted: bool, now: i64) {
        let Some(c) = self.conns.get(&id) else {
            return;
        };
        let (role, addr, code) = (c.role(), c.addr, req.code);
        let chat = role == Role::Master && c.init_app.eq_ignore_ascii_case("chat");
        if role == Role::Game && c.init_app.eq_ignore_ascii_case("chat") {
            return self.refuse(
                id,
                code,
                err::INVALID_AUTHENTICATION,
                "Photon Chat is served by the master server",
                encrypted,
                now,
            );
        }
        let token = match param(&req.params, key::TOKEN) {
            Some(Value::Str(t)) if self.tokens.contains_key(t) => t.clone(),
            Some(Value::Str(_)) => {
                self.log(&format!(
                    "photon: {} {} used an unknown or expired token",
                    role.label(),
                    RedactedLanAddr::new(addr)
                ));
                return self.refuse(
                    id,
                    code,
                    err::TOKEN_EXPIRED,
                    "Authentication token expired",
                    encrypted,
                    now,
                );
            }
            Some(_) => {
                return self.refuse(
                    id,
                    code,
                    err::INVALID_PARAMETERS,
                    "Token must be a string",
                    encrypted,
                    now,
                );
            }
            None => {
                let Some(app_id) = param(&req.params, key::APPLICATION_ID).and_then(Value::as_str)
                else {
                    return self.refuse(
                        id,
                        code,
                        err::INVALID_AUTHENTICATION,
                        "Invalid app id",
                        encrypted,
                        now,
                    );
                };
                let version = param(&req.params, key::APP_VERSION)
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let user_id = match param(&req.params, key::USER_ID).and_then(Value::as_str) {
                    Some(u) if !u.is_empty() => u.to_owned(),
                    _ => random_string(32, b"0123456789ABCDEF"),
                };
                let encryption = (role == Role::Name && code == op::AUTHENTICATE_ONCE)
                    .then(|| new_auth_encryption(c.sock, &req.params));
                let p = Persist {
                    app: (app_id.to_owned(), version),
                    user_id,
                    encryption,
                    invite: None,
                    refs: 0,
                    released: now,
                };
                let Some(t) = self.insert_auth_token(p) else {
                    return self.refuse(
                        id,
                        code,
                        err::SERVER_FORBIDDEN,
                        "Too many active auth tokens",
                        encrypted,
                        now,
                    );
                };
                t
            }
        };
        let Some(p) = self.tokens.get(&token) else {
            return;
        };
        let (app, user_id, encryption, invite) = (
            p.app.clone(),
            p.user_id.clone(),
            p.encryption,
            p.invite.clone(),
        );
        let mut params = vec![];
        let mut game_key = None;
        match role {
            Role::Name => {
                let Some(c) = self.conns.get(&id) else {
                    return;
                };
                let expected = param(&req.params, key::EXPECTED_PROTOCOL).and_then(Value::as_u8);
                let master = self.address_for(c, Role::Master, expected);
                params.push((key::USER_ID, Value::Str(user_id.clone())));
                params.push((key::ADDRESS, Value::Str(master)));
                params.push((key::TOKEN, Value::Str(token.clone())));
                if let Some(enc) = encryption {
                    let data = match enc {
                        Encryption::Payload(s) => vec![
                            (Value::Byte(0), Value::Byte(ENC_MODE_PAYLOAD)),
                            (Value::Byte(1), Value::Bytes(s.to_vec())),
                        ],
                        Encryption::Datagram {
                            enc,
                            hmac,
                            random_seq,
                        } => vec![
                            (
                                Value::Byte(0),
                                Value::Byte(if random_seq {
                                    ENC_MODE_DATAGRAM_RANDOM_SEQ
                                } else {
                                    ENC_MODE_DATAGRAM
                                }),
                            ),
                            (Value::Byte(1), Value::Bytes(enc.to_vec())),
                            (Value::Byte(2), Value::Bytes(hmac.to_vec())),
                        ],
                    };
                    params.push((
                        key::ENCRYPTION_DATA,
                        Value::Dict(
                            DictTy {
                                key: Ty::Byte,
                                val: Ty::Any,
                            },
                            data,
                        ),
                    ));
                }
            }
            Role::Master => {
                params.push((key::POSITION, Value::Int(0)));
                params.push((key::TOKEN, Value::Str(token.clone())));
                params.push((key::USER_ID, Value::Str(user_id.clone())));
            }
            Role::Game => {
                params.push((key::POSITION, Value::Int(0)));
                match invite.filter(|k| self.games.contains_key(k)) {
                    Some(k) => game_key = Some(k),
                    None => {
                        self.log(&format!(
                            "photon: game server client {} isn't invited to a room",
                            RedactedLanAddr::new(addr)
                        ));
                        return self.refuse(
                            id,
                            code,
                            err::SERVER_FORBIDDEN,
                            "Not invited to any game server",
                            encrypted,
                            now,
                        );
                    }
                }
            }
        }
        if chat
            && !self
                .chat
                .signed_in(id, &app.0, &user_id, (self.cfg.player)(addr))
        {
            self.log(&format!(
                "photon: chat front end {} asked to sign in as '{user_id}', another player's chat id",
                RedactedLanAddr::new(addr)
            ));
            return self.refuse(
                id,
                code,
                err::INVALID_AUTHENTICATION,
                "That user id is another player's",
                encrypted,
                now,
            );
        }
        let Some(p) = self.tokens.get_mut(&token) else {
            return;
        };
        let Some(c) = self.conns.get_mut(&id) else {
            return;
        };
        p.refs += 1;
        c.token = Some(token);
        c.user_id = user_id.clone();
        c.app = Some(app.clone());
        if let Some(k) = game_key {
            c.game = Some(k);
        }
        if role != Role::Name
            && let Some(Encryption::Payload(s)) = encryption
        {
            // AuthOnce: payload encryption with the secret the name server handed
            // out (Photon Cloud behaviour; Luxon leaves this out).
            c.aes = Some(Aes::new(&s));
        }
        self.log(&format!(
            "photon: {} {} signed in as '{user_id}' (app '{}' version '{}'){}",
            if chat { "chat front end" } else { role.label() },
            RedactedLanAddr::new(addr),
            app.0,
            app.1,
            if chat { ", Photon Chat" } else { "" }
        ));
        self.respond(id, resp(code, err::OK, None, params), 0, encrypted);
        if role == Role::Master
            && param(&req.params, key::LOBBY_STATS).and_then(Value::as_bool) == Some(true)
        {
            let stats = self.lobby_stats(&app, |_, _| true);
            self.send(
                id,
                &Msg::Event(EventMsg {
                    code: ev::LOBBY_STATS,
                    params: stats,
                }),
                0,
                false,
                false,
            );
        }
    }

    fn insert_auth_token(&mut self, p: Persist) -> Option<String> {
        const MAX_TOKENS: usize = 1024;
        if self.tokens.len() >= MAX_TOKENS {
            self.tokens.retain(|_, p| p.refs > 0);
        }
        if self.tokens.len() >= MAX_TOKENS {
            return None;
        }
        let t = new_token();
        self.tokens.insert(t.clone(), p);
        Some(t)
    }
}

fn new_auth_encryption(sock: usize, params: &Params) -> Encryption {
    let random_key32 = || {
        let mut s = [0u8; 32];
        let r = random_bytes(32);
        for (dst, src) in s.iter_mut().zip(r.iter()) {
            *dst = *src;
        }
        s
    };
    let expected = param(params, key::EXPECTED_PROTOCOL).and_then(Value::as_u8);
    let target_udp = !is_tcp(sock) || (is_ws(sock) && expected == Some(0));
    let req_mode = param(params, key::ENCRYPTION_MODE).and_then(Value::as_u8);
    match (target_udp, req_mode) {
        (true, Some(ENC_MODE_DATAGRAM)) => Encryption::Datagram {
            enc: random_key32(),
            hmac: random_key32(),
            random_seq: false,
        },
        (true, Some(ENC_MODE_DATAGRAM_RANDOM_SEQ)) => Encryption::Datagram {
            enc: random_key32(),
            hmac: random_key32(),
            random_seq: true,
        },
        _ => Encryption::Payload(random_key32()),
    }
}
