//! Quazal RMC protocol dispatch and handlers split out of `quazal.rs`.

use super::*;

impl QuazalEndpoint {
    /// Dispatches a decoded Quazal RMC request and returns the framed RMC response bytes.
    pub fn dispatch_rmc(&mut self, req: &RmcRequest, peer: SocketAddr) -> Vec<u8> {
        if crate::config::HookConfig::global().log.ubisoft_trace {
            crate::log!(
                "ubisoft rmc {} proto=0x{:02x} method={} call={} len={}",
                if self.is_auth { "auth" } else { "secure" },
                req.protocol_id,
                req.method_id,
                req.call_id,
                req.params.len()
            );
        }

        match req.protocol_id {
            PROTO_TICKET_GRANTING => self.handle_ticket_granting(req, peer),
            PROTO_SECURE_CONNECTION => self.handle_secure_connection(req, peer),
            PROTO_NAT_TRAVERSAL => self.handle_nat_traversal(req),
            PROTO_FRIENDS => self.handle_friends(req),
            PROTO_PRESENCE => self.handle_presence(req),
            PROTO_NOTIFICATION | PROTO_TRACKING => self.handle_noop_ok(req),
            PROTO_STORAGE | PROTO_DATA_STORE => self.handle_storage(req),
            PROTO_GAME_SESSION
            | PROTO_MATCHMAKING
            | PROTO_MATCHMAKING_EXT
            | PROTO_GAME_SESSION_EX => self.handle_game_session(req, peer),
            PROTO_PRIVILEGES => self.handle_privileges(req),
            PROTO_UBI_ACCOUNT => self.handle_ubi_account(req),
            _ => rmc::encode_rmc_error(req.protocol_id, req.call_id, ERR_UNIMPLEMENTED),
        }
    }

    fn handle_ticket_granting(&mut self, req: &RmcRequest, peer: SocketAddr) -> Vec<u8> {
        let pid = self.peer_state(peer).pid;
        // This copy's own Secure server: it listens on `server_ip` only.
        let secure_url = format!(
            "prudp:/address={};port={};CID=1;PID={};sid=1;stream=10;type=2",
            self.server_ip, self.secure_port, pid
        );
        let session_key = generate_session_rc4_key();
        let ticket = encode_session_ticket(pid, &session_key);
        store().lock().store_session_key(pid, session_key);

        let mut w = DdlWriter::new();
        match req.method_id {
            // Login (1) / LoginEx (2)
            1 | 2 => {
                w.write_u32(RESULT_OK);
                w.write_u32(pid);
                w.write_buffer(&ticket);
                w.write_string(&secure_url);
                w.write_u32(0); // special_protocols list len
                w.write_string("peerparty-quazal");
                w.write_string(""); // return_msg
                rmc::encode_rmc_success(
                    req.protocol_id,
                    req.call_id,
                    req.method_id,
                    &w.into_bytes(),
                )
            }
            // RequestTicket (3)
            3 => {
                w.write_u32(RESULT_OK);
                w.write_buffer(&ticket);
                rmc::encode_rmc_success(
                    req.protocol_id,
                    req.call_id,
                    req.method_id,
                    &w.into_bytes(),
                )
            }
            _ => rmc::encode_rmc_error(req.protocol_id, req.call_id, ERR_UNIMPLEMENTED),
        }
    }

    fn peer_url(&self, peer: SocketAddr) -> (std::net::Ipv4Addr, String) {
        let lan_ip = super::super::reachable_lan_ip(self.server_ip);
        let peer_ip = match peer.ip() {
            std::net::IpAddr::V4(v4) if !super::super::is_process_loopback(v4) => v4,
            _ => lan_ip,
        };
        let url = format!("prudp:/address={};port={}", peer_ip, peer.port());
        (lan_ip, url)
    }

    fn handle_secure_connection(&mut self, req: &RmcRequest, peer: SocketAddr) -> Vec<u8> {
        let (lan_ip, public_url) = self.peer_url(peer);

        let mut w = DdlWriter::new();
        match req.method_id {
            // Register (1) / RegisterEx (4)
            1 | 4 => {
                let mut r = DdlReader::new(&req.params);
                let client_url = r
                    .read_list_len()
                    .and_then(|n| if n > 0 { r.read_string() } else { None })
                    .map(|u| super::super::sanitize_host_url(&u, lan_ip))
                    .unwrap_or_else(|| public_url.clone());

                // Optional trailing ticket blob rotates per-session RC4 keys on Secure server.
                if let Some(ticket_bytes) = r.read_buffer()
                    && let Some((tpid, key)) = decode_session_ticket(&ticket_bytes)
                {
                    let st = self.peer_state(peer);
                    st.pid = tpid;
                    st.rotate_rc4(key);
                }

                let pid = self.peer_state(peer).pid;
                store().lock().register_url(pid, client_url);
                let conn_id = NEXT_CONN_ID.fetch_add(1, Ordering::Relaxed);
                w.write_u32(RESULT_OK);
                w.write_u32(conn_id);
                w.write_string(&public_url);
                rmc::encode_rmc_success(
                    req.protocol_id,
                    req.call_id,
                    req.method_id,
                    &w.into_bytes(),
                )
            }
            // RequestUrls (2)
            2 => {
                let pid = self.peer_state(peer).pid;
                let mut r = DdlReader::new(&req.params);
                let target_pid = r.read_u32().unwrap_or(pid);
                let url = store()
                    .lock()
                    .registered_urls
                    .get(&target_pid)
                    .cloned()
                    .unwrap_or_else(|| public_url.clone());
                w.write_u32(1);
                w.write_string(&url);
                rmc::encode_rmc_success(
                    req.protocol_id,
                    req.call_id,
                    req.method_id,
                    &w.into_bytes(),
                )
            }
            // TestConnectivity (3/5) / SendReport (6) / ReplaceURL (7)
            3 | 5 | 6 | 7 => {
                w.write_bool(true);
                rmc::encode_rmc_success(
                    req.protocol_id,
                    req.call_id,
                    req.method_id,
                    &w.into_bytes(),
                )
            }
            _ => rmc::encode_rmc_error(req.protocol_id, req.call_id, ERR_UNIMPLEMENTED),
        }
    }

    fn handle_nat_traversal(&mut self, req: &RmcRequest) -> Vec<u8> {
        let mut w = DdlWriter::new();
        match req.method_id {
            1..=3 => {
                w.write_u32(RESULT_OK);
                rmc::encode_rmc_success(
                    req.protocol_id,
                    req.call_id,
                    req.method_id,
                    &w.into_bytes(),
                )
            }
            4 => {
                w.write_buffer(&[0x50u8; 16]);
                rmc::encode_rmc_success(
                    req.protocol_id,
                    req.call_id,
                    req.method_id,
                    &w.into_bytes(),
                )
            }
            _ => rmc::encode_rmc_error(req.protocol_id, req.call_id, ERR_UNIMPLEMENTED),
        }
    }

    fn handle_friends(&self, req: &RmcRequest) -> Vec<u8> {
        let mut w = DdlWriter::new();
        let peers = crate::net::lan_if_started()
            .map(|l| l.peers())
            .unwrap_or_default();
        w.write_u32(peers.len() as u32);
        for (p, name) in peers {
            w.write_u32(pid_from_peer(p));
            w.write_string(&name);
            w.write_u32(1); // status = online
        }
        rmc::encode_rmc_success(req.protocol_id, req.call_id, req.method_id, &w.into_bytes())
    }

    fn handle_presence(&self, req: &RmcRequest) -> Vec<u8> {
        let mut w = DdlWriter::new();
        match req.method_id {
            // SetPresence (1)
            1 => {
                let mut r = DdlReader::new(&req.params);
                if let Some(status) = r.read_string() {
                    store().lock().local_presence = status;
                }
                w.write_u32(RESULT_OK);
            }
            // GetPresence (2) / default
            _ => {
                let status = store().lock().local_presence.clone();
                w.write_u32(RESULT_OK);
                w.write_string(&status);
            }
        }
        rmc::encode_rmc_success(req.protocol_id, req.call_id, req.method_id, &w.into_bytes())
    }

    fn handle_noop_ok(&self, req: &RmcRequest) -> Vec<u8> {
        let mut w = DdlWriter::new();
        w.write_u32(RESULT_OK);
        rmc::encode_rmc_success(req.protocol_id, req.call_id, req.method_id, &w.into_bytes())
    }

    fn handle_storage(&self, req: &RmcRequest) -> Vec<u8> {
        let mut w = DdlWriter::new();
        match req.method_id {
            // GetObject (1): empty payload, safe default
            1 => {
                w.write_u32(RESULT_OK);
                w.write_buffer(&[]);
            }
            // PutObject (2) / DeleteObject (3)
            _ => {
                w.write_u32(RESULT_OK);
            }
        }
        rmc::encode_rmc_success(req.protocol_id, req.call_id, req.method_id, &w.into_bytes())
    }

    fn read_optional_attrs(r: &mut DdlReader<'_>) -> HashMap<String, String> {
        let mut attrs = HashMap::new();
        let Some(count) = r.read_list_len() else {
            return attrs;
        };
        for _ in 0..count.min(16) {
            let (Some(k), Some(v)) = (r.read_string(), r.read_string()) else {
                break;
            };
            if !k.is_empty() {
                attrs.insert(k, v);
            }
        }
        attrs
    }

    fn write_attrs(w: &mut DdlWriter, attrs: &HashMap<String, String>) {
        let mut pairs: Vec<(&String, &String)> = attrs.iter().take(16).collect();
        pairs.sort_by_key(|(k, _)| *k);
        w.write_u32(pairs.len() as u32);
        for (k, v) in pairs {
            w.write_string(k);
            w.write_string(v);
        }
    }

    fn handle_game_session(&mut self, req: &RmcRequest, peer: SocketAddr) -> Vec<u8> {
        let pid = self.peer_state(peer).pid;
        let (_lan_ip, default_url) = self.peer_url(peer);

        let mut r = DdlReader::new(&req.params);
        let mut w = DdlWriter::new();
        match req.method_id {
            // CreateSession (1)
            1 => {
                let type_id = r.read_u32().unwrap_or(1);
                let max_players = r.read_u32().unwrap_or(8);
                let name = r
                    .read_string()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "LAN Session".to_string());
                let attrs = Self::read_optional_attrs(&mut r);
                let rec = create_session_with_host(
                    type_id,
                    name,
                    max_players,
                    pid,
                    default_url,
                    attrs,
                    None,
                );
                w.write_u32(rec.type_id);
                w.write_u32(rec.session_id);
                rmc::encode_rmc_success(
                    req.protocol_id,
                    req.call_id,
                    req.method_id,
                    &w.into_bytes(),
                )
            }
            // UpdateSession (2)
            2 => {
                let _type_id = r.read_u32().unwrap_or(1);
                let Some(session_id) = r.read_u32() else {
                    return rmc::encode_rmc_error(req.protocol_id, req.call_id, ERR_MISSING_DATA);
                };
                let name = r.read_string();
                let attrs = Self::read_optional_attrs(&mut r);
                if update_session(session_id, pid, name, attrs).is_none() {
                    return rmc::encode_rmc_error(req.protocol_id, req.call_id, ERR_MISSING_DATA);
                }
                w.write_u32(RESULT_OK);
                rmc::encode_rmc_success(
                    req.protocol_id,
                    req.call_id,
                    req.method_id,
                    &w.into_bytes(),
                )
            }
            // LeaveSession (3) / DeleteSession (4)
            3 | 4 => {
                let _type_id = r.read_u32().unwrap_or(1);
                let Some(session_id) = r.read_u32() else {
                    return rmc::encode_rmc_error(req.protocol_id, req.call_id, ERR_MISSING_DATA);
                };
                let ok = leave_session(session_id, pid, req.method_id == 4);
                if req.method_id == 4 && !ok {
                    return rmc::encode_rmc_error(req.protocol_id, req.call_id, ERR_MISSING_DATA);
                }
                w.write_u32(RESULT_OK);
                rmc::encode_rmc_success(
                    req.protocol_id,
                    req.call_id,
                    req.method_id,
                    &w.into_bytes(),
                )
            }
            // JoinSession (5) / AddParticipants (6)
            5 | 6 => {
                let _type_id = r.read_u32().unwrap_or(1);
                let Some(session_id) = r.read_u32() else {
                    return rmc::encode_rmc_error(req.protocol_id, req.call_id, ERR_MISSING_DATA);
                };
                let Some(rec) = join_session(session_id, pid) else {
                    return rmc::encode_rmc_error(req.protocol_id, req.call_id, ERR_MISSING_DATA);
                };
                w.write_u32(rec.type_id);
                w.write_u32(rec.session_id);
                w.write_u32(rec.host_pid);
                w.write_string(&rec.host_url);
                w.write_u32(rec.participants.len() as u32);
                for p in &rec.participants {
                    w.write_u32(*p);
                }
                Self::write_attrs(&mut w, &rec.attrs);
                rmc::encode_rmc_success(
                    req.protocol_id,
                    req.call_id,
                    req.method_id,
                    &w.into_bytes(),
                )
            }
            // SearchSessions (7) / FindById (8)
            7 | 8 => {
                let list = if req.method_id == 8 {
                    let _type_id = r.read_u32().unwrap_or(1);
                    let sid = r.read_u32().unwrap_or(0);
                    find_session(sid).into_iter().collect()
                } else {
                    let type_id = r.read_u32();
                    search_sessions(type_id)
                };
                w.write_u32(list.len() as u32);
                for rec in &list {
                    w.write_u32(rec.type_id);
                    w.write_u32(rec.session_id);
                    w.write_u32(rec.host_pid);
                    w.write_string(&rec.host_url);
                    w.write_string(&rec.name);
                    w.write_u32(rec.max_players);
                    w.write_u32(rec.participants.len() as u32);
                    Self::write_attrs(&mut w, &rec.attrs);
                }
                rmc::encode_rmc_success(
                    req.protocol_id,
                    req.call_id,
                    req.method_id,
                    &w.into_bytes(),
                )
            }
            _ => rmc::encode_rmc_error(req.protocol_id, req.call_id, ERR_UNIMPLEMENTED),
        }
    }

    fn handle_privileges(&self, req: &RmcRequest) -> Vec<u8> {
        // Strictly grant basic online multiplayer privilege only — never DLC, store, or
        // paid content privileges (LEGAL.md).
        let mut w = DdlWriter::new();
        match req.method_id {
            1 | 2 => {
                w.write_u32(1);
                w.write_u32(1);
                w.write_string("OnlinePlay");
                rmc::encode_rmc_success(
                    req.protocol_id,
                    req.call_id,
                    req.method_id,
                    &w.into_bytes(),
                )
            }
            _ => rmc::encode_rmc_error(req.protocol_id, req.call_id, ERR_UNIMPLEMENTED),
        }
    }

    fn handle_ubi_account(&self, req: &RmcRequest) -> Vec<u8> {
        let mut w = DdlWriter::new();
        let pid = local_pid();
        let name = local_player_name();
        let uuid = local_profile_uuid();
        match req.method_id {
            1 => {
                w.write_u32(pid);
                w.write_string(&name);
                w.write_string(&uuid);
                rmc::encode_rmc_success(
                    req.protocol_id,
                    req.call_id,
                    req.method_id,
                    &w.into_bytes(),
                )
            }
            2 => {
                w.write_u32(1);
                w.write_u32(pid);
                w.write_string(&name);
                w.write_string(&uuid);
                rmc::encode_rmc_success(
                    req.protocol_id,
                    req.call_id,
                    req.method_id,
                    &w.into_bytes(),
                )
            }
            _ => rmc::encode_rmc_error(req.protocol_id, req.call_id, ERR_UNIMPLEMENTED),
        }
    }
}

pub(super) fn apply_member_status(
    s: &mut SessionStore,
    lobby: &str,
    pid: u32,
    local: u32,
    status: MemberStatus,
) {
    if matches!(status, MemberStatus::Closed) {
        let closed_ids: Vec<u32> = s
            .sessions
            .iter()
            .filter_map(|(&sid, rec)| (rec.lobby_id.as_deref() == Some(lobby)).then_some(sid))
            .collect();
        for sid in closed_ids {
            let _ = s.remove_session(sid);
        }
        return;
    }
    let mut remove_ids = Vec::new();
    for (&sid, rec) in s.sessions.iter_mut() {
        if rec.lobby_id.as_deref() != Some(lobby) {
            continue;
        }
        match status {
            MemberStatus::Joined => {
                if !rec.participants.contains(&pid)
                    && (rec.participants.len() as u32) < rec.max_players
                {
                    rec.participants.push(pid);
                }
            }
            MemberStatus::Left | MemberStatus::Disconnected | MemberStatus::Kicked => {
                rec.participants.retain(|&p| p != pid);
                if rec.participants.is_empty() || pid == local {
                    remove_ids.push(sid);
                }
            }
            MemberStatus::Promoted => {
                rec.host_pid = pid;
            }
            MemberStatus::Closed => {}
        }
    }
    for sid in remove_ids {
        let _ = s.remove_session(sid);
    }
}
