//! Redirector, Util, Authentication, UserSessions, Messaging, and Association handlers.

use std::collections::{BTreeMap, VecDeque};
use std::net::Ipv4Addr;
use std::sync::atomic::Ordering;

use peerparty_core::PeerId;

use super::super::frame::FireFrame;
use super::super::tdf::{TdfObjectId, TdfTag, TdfType, TdfValue, TdfWriter, find_field};
use super::super::{MSG_SOCK, qos};
use super::builders::{
    build_extended_data_group, build_extended_data_update, build_notify_message, build_user_added,
    build_user_identification,
};
use super::state::{
    CMD_ASSOC_ADD_USERS, CMD_ASSOC_GET_LIST_FOR_USER, CMD_ASSOC_GET_LISTS, CMD_ASSOC_REMOVE_USERS,
    CMD_AUTH_EXPRESS_LOGIN, CMD_AUTH_GET_AUTH_TOKEN, CMD_AUTH_LIST_PERSONAS,
    CMD_AUTH_LIST_USER_ENTITLEMENTS2, CMD_AUTH_LOGIN, CMD_AUTH_LOGIN_PERSONA, CMD_AUTH_LOGOUT,
    CMD_AUTH_ORIGIN_LOGIN, CMD_AUTH_SILENT_LOGIN, CMD_MSG_FETCH_MESSAGES, CMD_MSG_GET_MESSAGES,
    CMD_MSG_PURGE_MESSAGES, CMD_MSG_SEND_MESSAGE, CMD_MSG_TOUCH_MESSAGES,
    CMD_REDIR_GET_SERVER_INSTANCE, CMD_US_FETCH_EXTENDED_DATA, CMD_US_LOOKUP_GEOIP,
    CMD_US_LOOKUP_USER, CMD_US_LOOKUP_USERS, CMD_US_LOOKUP_USERS_BY_PREFIX,
    CMD_US_LOOKUP_USERS_IDENT, CMD_US_RESUME_SESSION, CMD_US_SET_USER_INFO_ATTR,
    CMD_US_UPDATE_CLIENT_DATA, CMD_US_UPDATE_EXTENDED_DATA_ATTR, CMD_US_UPDATE_HARDWARE_FLAGS,
    CMD_US_UPDATE_NETWORK_INFO, CMD_UTIL_FETCH_CLIENT_CONFIG, CMD_UTIL_GET_TELEMETRY_SERVER,
    CMD_UTIL_GET_TICKER_SERVER, CMD_UTIL_LOCALIZE_STRINGS, CMD_UTIL_PING, CMD_UTIL_POST_AUTH,
    CMD_UTIL_PRE_AUTH, CMD_UTIL_SET_CLIENT_DATA, CMD_UTIL_SET_CLIENT_METRICS,
    CMD_UTIL_SET_CONNECTION_STATE, CMD_UTIL_USER_SETTINGS_LOAD, CMD_UTIL_USER_SETTINGS_LOAD_ALL,
    CMD_UTIL_USER_SETTINGS_SAVE, COMP_ASSOCIATION, COMP_AUTH, COMP_GAMEMANAGER, COMP_MESSAGING,
    COMP_REDIRECTOR, COMP_USERSESSIONS, COMP_UTIL, NEXT_MSG_ID, NOTIFY_MSG_MESSAGE,
    NOTIFY_US_EXTENDED_DATA_UPDATE, NOTIFY_US_USER_ADDED, NOTIFY_US_USER_SESSION_LOGIN, NetInfo,
    blaze_id, hub, local_identity, now_unix_secs, peer_net_info,
};

// ---- Component 0x0005: Redirector ----

pub(super) fn handle_redirector(
    req: &FireFrame,
    server_ip: Ipv4Addr,
    main_port: u16,
) -> (FireFrame, Vec<FireFrame>) {
    if req.command == CMD_REDIR_GET_SERVER_INSTANCE {
        let ip_str = server_ip.to_string();
        let ip_u32 = i64::from(u32::from(server_ip));
        let addr_group = TdfValue::Group(vec![
            (TdfTag::from_str_lossy("HOST"), TdfValue::String(ip_str)),
            (TdfTag::from_str_lossy("IP"), TdfValue::VarInt(ip_u32)),
            (
                TdfTag::from_str_lossy("PORT"),
                TdfValue::VarInt(i64::from(main_port)),
            ),
        ]);
        let mut w = TdfWriter::new();
        w.field("ADDR", &TdfValue::union_valu(0, addr_group));
        w.int("SECU", 0);
        w.string("TSVN", "");
        w.int("XDNS", 0);
        return (FireFrame::response(req, w.into_bytes()), Vec::new());
    }
    (FireFrame::response(req, Vec::new()), Vec::new())
}

// ---- Component 0x0009: Util ----

fn default_util_conf() -> BTreeMap<String, String> {
    let mut conf = BTreeMap::new();
    // Blaze clients require sorted CONF keys and explicit time units (e.g. "15s").
    conf.insert("connIdleTimeout".into(), "60s".into());
    conf.insert("defaultRequestTimeout".into(), "30s".into());
    conf.insert("pingPeriod".into(), "15s".into());
    conf.insert("voipHeadsetUpdateRate".into(), "1000".into());
    conf
}

pub(super) fn handle_util(
    req: &FireFrame,
    fields: &[(TdfTag, TdfValue)],
    server_ip: Ipv4Addr,
) -> (FireFrame, Vec<FireFrame>) {
    let mut w = TdfWriter::new();

    match req.command {
        CMD_UTIL_FETCH_CLIENT_CONFIG => {
            w.field("CONF", &TdfValue::string_map(&default_util_conf()));
        }
        CMD_UTIL_PING => {
            w.int("STIM", now_unix_secs());
        }
        CMD_UTIL_LOCALIZE_STRINGS => {
            w.field("SMAP", &TdfValue::string_map(&BTreeMap::new()));
        }
        CMD_UTIL_GET_TELEMETRY_SERVER => {
            let ip_str = server_ip.to_string();
            write_telemetry_fields(&mut w, &ip_str);
        }
        CMD_UTIL_GET_TICKER_SERVER => {
            let ip_str = server_ip.to_string();
            write_ticker_fields(&mut w, &ip_str);
        }
        CMD_UTIL_PRE_AUTH => {
            let ip_str = server_ip.to_string();
            let qos_port = i64::from(qos::udp_port_or_default());
            w.string("ASRC", "300294");
            w.field(
                "CIDS",
                &TdfValue::List {
                    elem_type: TdfType::VarInt,
                    items: vec![
                        TdfValue::VarInt(i64::from(COMP_AUTH)),
                        TdfValue::VarInt(i64::from(COMP_GAMEMANAGER)),
                        TdfValue::VarInt(i64::from(COMP_REDIRECTOR)),
                        TdfValue::VarInt(i64::from(COMP_UTIL)),
                        TdfValue::VarInt(i64::from(COMP_MESSAGING)),
                        TdfValue::VarInt(i64::from(COMP_ASSOCIATION)),
                        TdfValue::VarInt(i64::from(COMP_USERSESSIONS)),
                    ],
                },
            );
            w.field(
                "CONF",
                &TdfValue::Group(vec![(
                    TdfTag::from_str_lossy("CONF"),
                    TdfValue::string_map(&default_util_conf()),
                )]),
            );
            w.string("INST", "peerparty-blaze");
            w.string("NASP", "cem_ea_id");
            w.string("PILD", "");
            w.string("PLAT", "pc");
            let qos_server = TdfValue::Group(vec![
                (TdfTag::from_str_lossy("PSA"), TdfValue::String(ip_str)),
                (TdfTag::from_str_lossy("PSP"), TdfValue::VarInt(qos_port)),
                (
                    TdfTag::from_str_lossy("SNA"),
                    TdfValue::String("peerparty".into()),
                ),
            ]);
            let ltps = TdfValue::Map {
                key_type: TdfType::String,
                val_type: TdfType::Group,
                entries: vec![(TdfValue::String("lan".into()), qos_server.clone())],
            };
            w.field(
                "QOSS",
                &TdfValue::Group(vec![
                    (TdfTag::from_str_lossy("BWPS"), qos_server),
                    (TdfTag::from_str_lossy("LNP"), TdfValue::VarInt(10)),
                    (TdfTag::from_str_lossy("LTPS"), ltps),
                    (TdfTag::from_str_lossy("SVID"), TdfValue::VarInt(1161889797)),
                ]),
            );
            w.string("RSRC", "300294");
            w.string("SVER", "Blaze 15.1.1.1.0 (PeerParty)");
        }
        CMD_UTIL_POST_AUTH => {
            let (_, uid, _) = local_identity();
            let ip_str = server_ip.to_string();
            let tele = vec![
                (
                    TdfTag::from_str_lossy("ADRS"),
                    TdfValue::String(ip_str.clone()),
                ),
                (TdfTag::from_str_lossy("PORT"), TdfValue::VarInt(9988)),
                (
                    TdfTag::from_str_lossy("SESS"),
                    TdfValue::String("peerparty-tel".into()),
                ),
            ];
            let tick = vec![
                (TdfTag::from_str_lossy("ADRS"), TdfValue::String(ip_str)),
                (TdfTag::from_str_lossy("PORT"), TdfValue::VarInt(8999)),
                (
                    TdfTag::from_str_lossy("SKEY"),
                    TdfValue::String("peerparty-ticker".into()),
                ),
            ];
            w.field("PSS", &TdfValue::Group(Vec::new()));
            w.field("TELE", &TdfValue::Group(tele));
            w.field("TICK", &TdfValue::Group(tick));
            w.field(
                "UROP",
                &TdfValue::Group(vec![
                    (TdfTag::from_str_lossy("TMOP"), TdfValue::VarInt(1)),
                    (TdfTag::from_str_lossy("UID"), TdfValue::VarInt(uid)),
                ]),
            );
        }
        CMD_UTIL_USER_SETTINGS_LOAD => {
            let key = find_field(fields, "KEY")
                .and_then(TdfValue::as_str)
                .unwrap_or("");
            let val = hub()
                .user_settings
                .lock()
                .get(key)
                .cloned()
                .unwrap_or_default();
            w.string("DATA", &val);
            w.string("KEY", key);
        }
        CMD_UTIL_USER_SETTINGS_SAVE => {
            const MAX_USER_SETTINGS: usize = 256;
            const MAX_SETTING_KEY_LEN: usize = 128;
            const MAX_SETTING_VAL_LEN: usize = 16 * 1024;
            if let Some(key) = find_field(fields, "KEY").and_then(TdfValue::as_str) {
                let data = find_field(fields, "DATA")
                    .and_then(TdfValue::as_str)
                    .unwrap_or("");
                if key.len() <= MAX_SETTING_KEY_LEN && data.len() <= MAX_SETTING_VAL_LEN {
                    let mut map = hub().user_settings.lock();
                    if map.contains_key(key) || map.len() < MAX_USER_SETTINGS {
                        map.insert(key.to_string(), data.to_string());
                    }
                }
            }
        }
        CMD_UTIL_USER_SETTINGS_LOAD_ALL => {
            let snapshot = hub().user_settings.lock().clone();
            w.field("SMAP", &TdfValue::string_map(&snapshot));
        }
        CMD_UTIL_SET_CLIENT_DATA | CMD_UTIL_SET_CLIENT_METRICS | CMD_UTIL_SET_CONNECTION_STATE => {}
        _ => {}
    }

    (FireFrame::response(req, w.into_bytes()), Vec::new())
}

fn write_telemetry_fields(w: &mut TdfWriter, ip_str: &str) {
    w.string("ADRS", ip_str);
    w.int("ANON", 0);
    w.string("DISA", "AD,AF,AG");
    w.string("FILT", "");
    w.int("LOC", 0);
    w.string("NOOK", "");
    w.int("PORT", 9988);
    w.int("SDLY", 15000);
    w.string("SESS", "peerparty-tel");
    w.string("SKEY", "peerparty-key");
    w.int("SPCT", 75);
    w.string("STIM", "15s");
    w.string("SVCN", "peerparty");
}

fn write_ticker_fields(w: &mut TdfWriter, ip_str: &str) {
    w.string("ADRS", ip_str);
    w.int("PORT", 8999);
    w.string("SKEY", "peerparty-ticker");
}

// ---- Component 0x0001: Authentication ----

pub(super) fn handle_auth(req: &FireFrame) -> (FireFrame, Vec<FireFrame>) {
    let (me, uid, name) = local_identity();
    let mut w = TdfWriter::new();
    let mut notifs = Vec::new();

    match req.command {
        // Strictly empty entitlement list — never unlock paid store or DLC content (LEGAL.md).
        CMD_AUTH_LIST_USER_ENTITLEMENTS2 => {
            w.field(
                "NLST",
                &TdfValue::List {
                    elem_type: TdfType::Group,
                    items: Vec::new(),
                },
            );
        }
        CMD_AUTH_GET_AUTH_TOKEN => {
            w.string("AUTH", &format!("peerparty-auth-{uid:x}"));
        }
        CMD_AUTH_LOGIN
        | CMD_AUTH_SILENT_LOGIN
        | CMD_AUTH_EXPRESS_LOGIN
        | CMD_AUTH_LOGIN_PERSONA
        | CMD_AUTH_ORIGIN_LOGIN => {
            let sess_key = format!("peerparty-sess-{uid:x}");
            let mail = format!("{name}@lan.local");
            let now = now_unix_secs();
            let sess_group = TdfValue::Group(vec![
                (TdfTag::from_str_lossy("BUID"), TdfValue::VarInt(uid)),
                (TdfTag::from_str_lossy("FRST"), TdfValue::VarInt(0)),
                (
                    TdfTag::from_str_lossy("KEY"),
                    TdfValue::String(sess_key.clone()),
                ),
                (TdfTag::from_str_lossy("LLOG"), TdfValue::VarInt(now)),
                (
                    TdfTag::from_str_lossy("MAIL"),
                    TdfValue::String(mail.clone()),
                ),
                (
                    TdfTag::from_str_lossy("PDTL"),
                    TdfValue::Group(vec![
                        (
                            TdfTag::from_str_lossy("DSNM"),
                            TdfValue::String(name.clone()),
                        ),
                        (TdfTag::from_str_lossy("LAST"), TdfValue::VarInt(now)),
                        (TdfTag::from_str_lossy("PID"), TdfValue::VarInt(uid)),
                        (TdfTag::from_str_lossy("STAS"), TdfValue::VarInt(2)),
                        (TdfTag::from_str_lossy("XREF"), TdfValue::VarInt(0)),
                    ]),
                ),
                (TdfTag::from_str_lossy("UID"), TdfValue::VarInt(uid)),
            ]);
            w.string("DSNM", &name);
            w.string("MAIL", &mail);
            w.int("PID", uid);
            w.field("SESS", &sess_group);
            w.string("SKEY", &sess_key);
            w.int("UID", uid);

            // Push UserAdded + UserSessionExtendedDataUpdate + UserSessionLogin notifications.
            let net = hub().net_info.lock().clone();
            notifs.push(FireFrame::notify(
                COMP_USERSESSIONS,
                NOTIFY_US_USER_ADDED,
                build_user_added(me, &name, net.clone()),
            ));
            notifs.push(FireFrame::notify(
                COMP_USERSESSIONS,
                NOTIFY_US_EXTENDED_DATA_UPDATE,
                build_extended_data_update(uid, &net),
            ));
            notifs.push(FireFrame::notify(
                COMP_USERSESSIONS,
                NOTIFY_US_USER_SESSION_LOGIN,
                build_user_added(me, &name, net),
            ));
        }
        CMD_AUTH_LIST_PERSONAS => {
            let persona = TdfValue::Group(vec![
                (TdfTag::from_str_lossy("DSNM"), TdfValue::String(name)),
                (
                    TdfTag::from_str_lossy("LAST"),
                    TdfValue::VarInt(now_unix_secs()),
                ),
                (TdfTag::from_str_lossy("PID"), TdfValue::VarInt(uid)),
                (TdfTag::from_str_lossy("STAS"), TdfValue::VarInt(2)),
                (TdfTag::from_str_lossy("XREF"), TdfValue::VarInt(0)),
            ]);
            w.field(
                "PINL",
                &TdfValue::List {
                    elem_type: TdfType::Group,
                    items: vec![persona],
                },
            );
        }
        CMD_AUTH_LOGOUT => {}
        _ => {}
    }

    (FireFrame::response(req, w.into_bytes()), notifs)
}

// ---- Component 0x7802: UserSessions ----

pub(super) fn handle_user_sessions(
    req: &FireFrame,
    fields: &[(TdfTag, TdfValue)],
) -> (FireFrame, Vec<FireFrame>) {
    let (me, local_uid, local_name) = local_identity();
    let mut w = TdfWriter::new();
    let mut notifs = Vec::new();

    match req.command {
        CMD_US_UPDATE_NETWORK_INFO => {
            let mut info = hub().net_info.lock().clone();
            if let Some(addr_val) = find_field(fields, "ADDR") {
                extract_net_info(addr_val, &mut info);
            }
            *hub().net_info.lock() = info.clone();
            if crate::net::lan_if_started().is_some() {
                crate::net::set_presence(
                    "blaze",
                    vec![("blaze:port".into(), info.ext_port.to_string())],
                );
            }
            notifs.push(FireFrame::notify(
                COMP_USERSESSIONS,
                NOTIFY_US_EXTENDED_DATA_UPDATE,
                build_extended_data_update(local_uid, &info),
            ));
        }
        CMD_US_FETCH_EXTENDED_DATA => {
            let target_uid = find_field(fields, "BUID")
                .or_else(|| find_field(fields, "UID"))
                .and_then(TdfValue::as_i64)
                .unwrap_or(local_uid);
            let net = resolve_net_info_by_uid(target_uid);
            w.field("DATA", &build_extended_data_group(&net));
        }
        CMD_US_LOOKUP_USER => {
            let target_uid = find_field(fields, "ID")
                .or_else(|| find_field(fields, "UID"))
                .and_then(TdfValue::as_i64);
            let target_name = find_field(fields, "NAME").and_then(TdfValue::as_str);
            let (peer, name, net) = resolve_user(me, &local_name, target_uid, target_name);
            w.field("EDAT", &build_extended_data_group(&net));
            w.int("FLGS", 3);
            w.field("USER", &build_user_identification(blaze_id(peer), &name));
        }
        CMD_US_LOOKUP_USERS | CMD_US_LOOKUP_USERS_BY_PREFIX | CMD_US_LOOKUP_USERS_IDENT => {
            let prefix = find_field(fields, "PREF").and_then(TdfValue::as_str);
            let mut items = Vec::new();
            let mut all_users = vec![(me, local_name.clone(), hub().net_info.lock().clone())];
            if let Some(lan) = crate::net::lan_if_started() {
                for (peer, name) in lan.peers() {
                    if peer != me {
                        all_users.push((peer, name, peer_net_info(lan, peer)));
                    }
                }
            }
            for (peer, name, net) in all_users {
                if let Some(p) = prefix
                    && name
                        .as_bytes()
                        .get(..p.len())
                        .is_none_or(|h| !h.eq_ignore_ascii_case(p.as_bytes()))
                {
                    continue;
                }
                items.push(TdfValue::Group(vec![
                    (
                        TdfTag::from_str_lossy("EDAT"),
                        build_extended_data_group(&net),
                    ),
                    (TdfTag::from_str_lossy("FLGS"), TdfValue::VarInt(3)),
                    (
                        TdfTag::from_str_lossy("USER"),
                        build_user_identification(blaze_id(peer), &name),
                    ),
                ]));
            }
            w.field(
                "ULST",
                &TdfValue::List {
                    elem_type: TdfType::Group,
                    items,
                },
            );
        }
        CMD_US_LOOKUP_GEOIP => {
            w.string("CITY", "LAN");
            w.string("CO", "US");
            w.field("LAT", &TdfValue::Float(0.0));
            w.field("LON", &TdfValue::Float(0.0));
            w.string("ST", "");
            w.string("TZ", "UTC");
            w.int("UID", local_uid);
        }
        CMD_US_UPDATE_EXTENDED_DATA_ATTR
        | CMD_US_UPDATE_HARDWARE_FLAGS
        | CMD_US_UPDATE_CLIENT_DATA
        | CMD_US_SET_USER_INFO_ATTR
        | CMD_US_RESUME_SESSION => {}
        _ => {}
    }

    (FireFrame::response(req, w.into_bytes()), notifs)
}

fn extract_net_info(val: &TdfValue, out: &mut NetInfo) {
    let group = match val {
        TdfValue::Group(g) => Some(g.as_slice()),
        TdfValue::Union(u) => u.value.as_ref().and_then(|(_, v)| v.as_group()),
        _ => None,
    };
    let Some(fields) = group else {
        return;
    };
    if let Some(exip) = find_field(fields, "EXIP").and_then(TdfValue::as_group) {
        if let Some(ip) = find_field(exip, "IP").and_then(TdfValue::as_u64) {
            out.ext_ip = ip as u32;
        }
        if let Some(port) = find_field(exip, "PORT").and_then(TdfValue::as_u64) {
            out.ext_port = port as u16;
        }
    }
    if let Some(inip) = find_field(fields, "INIP").and_then(TdfValue::as_group) {
        if let Some(ip) = find_field(inip, "IP").and_then(TdfValue::as_u64) {
            out.int_ip = ip as u32;
        }
        if let Some(port) = find_field(inip, "PORT").and_then(TdfValue::as_u64) {
            out.int_port = port as u16;
        }
    }
}

fn resolve_net_info_by_uid(uid: i64) -> NetInfo {
    if let Some(lan) = crate::net::lan_if_started()
        && let Some(peer) = lan.find_peer(|peer| blaze_id(peer) == uid)
    {
        return peer_net_info(lan, peer);
    }
    hub().net_info.lock().clone()
}

fn resolve_user(
    me: PeerId,
    local_name: &str,
    target_uid: Option<i64>,
    target_name: Option<&str>,
) -> (PeerId, String, NetInfo) {
    if let Some(lan) = crate::net::lan_if_started() {
        for (peer, name) in lan.peers() {
            let uid_match = target_uid.is_some_and(|u| blaze_id(peer) == u);
            let name_match = target_name.is_some_and(|n| name.eq_ignore_ascii_case(n));
            if uid_match || name_match {
                return (peer, name, peer_net_info(lan, peer));
            }
        }
    }
    (me, local_name.to_string(), hub().net_info.lock().clone())
}

// ---- Component 0x000F: Messaging ----

fn extract_message_body(fields: &[(TdfTag, TdfValue)]) -> String {
    let Some(map) = find_field(fields, "ATTR").map(TdfValue::as_string_map) else {
        return String::new();
    };
    if let Some(body) = map.get("body") {
        return body.clone();
    }
    if let Some((_, body)) = map.iter().find(|(k, _)| k.eq_ignore_ascii_case("body")) {
        return body.clone();
    }
    if map.len() == 1 {
        return map.values().next().cloned().unwrap_or_default();
    }
    String::new()
}

pub(super) fn handle_messaging(
    req: &FireFrame,
    fields: &[(TdfTag, TdfValue)],
) -> (FireFrame, Vec<FireFrame>) {
    let (me, local_uid, _) = local_identity();
    let mut w = TdfWriter::new();
    let mut notifs = Vec::new();

    match req.command {
        CMD_MSG_SEND_MESSAGE => {
            let msg_id = NEXT_MSG_ID.fetch_add(1, Ordering::Relaxed) as i64;
            w.int("MGID", msg_id);
            let body = extract_message_body(fields);
            let target_uid = find_field(fields, "TARG")
                .and_then(|v| match v {
                    TdfValue::ObjectId(oid) => Some(oid.entity_id),
                    TdfValue::VarInt(n) => Some(*n),
                    _ => None,
                })
                .unwrap_or(local_uid);

            let mut delivered_remote = false;
            if let Some(lan) = crate::net::lan_if_started() {
                for peer in lan.peer_ids() {
                    if peer != me && blaze_id(peer) == target_uid {
                        let _ = lan.send(
                            peer,
                            MSG_SOCK,
                            0,
                            body.as_bytes(),
                            peerparty_core::SendOpts::RELIABLE,
                        );
                        delivered_remote = true;
                        break;
                    }
                }
            }
            if !delivered_remote && target_uid == local_uid {
                notifs.push(FireFrame::notify(
                    COMP_MESSAGING,
                    NOTIFY_MSG_MESSAGE,
                    build_notify_message(msg_id, local_uid, target_uid, &body),
                ));
            }
        }
        CMD_MSG_FETCH_MESSAGES | CMD_MSG_GET_MESSAGES => {
            let drained: VecDeque<(i64, i64, String)> = {
                let mut q = hub().messages.lock();
                std::mem::take(&mut *q)
            };
            w.int("CONT", drained.len() as i64);
            for (msg_id, from_uid, text) in drained {
                notifs.push(FireFrame::notify(
                    COMP_MESSAGING,
                    NOTIFY_MSG_MESSAGE,
                    build_notify_message(msg_id, from_uid, local_uid, &text),
                ));
            }
        }
        CMD_MSG_PURGE_MESSAGES | CMD_MSG_TOUCH_MESSAGES => {}
        _ => {}
    }

    (FireFrame::response(req, w.into_bytes()), notifs)
}

// ---- Component 0x0019: Association (Friends List) ----

pub(super) fn handle_association(req: &FireFrame) -> (FireFrame, Vec<FireFrame>) {
    let (me, _, _) = local_identity();
    let mut w = TdfWriter::new();

    match req.command {
        CMD_ASSOC_ADD_USERS
        | CMD_ASSOC_REMOVE_USERS
        | CMD_ASSOC_GET_LIST_FOR_USER
        | CMD_ASSOC_GET_LISTS => {
            let mut members = Vec::new();
            if let Some(lan) = crate::net::lan_if_started() {
                for (peer, name) in lan.peers() {
                    if peer == me {
                        continue;
                    }
                    let uid = blaze_id(peer);
                    members.push(TdfValue::Group(vec![
                        (
                            TdfTag::from_str_lossy("LMID"),
                            TdfValue::Group(vec![
                                (TdfTag::from_str_lossy("ID"), TdfValue::VarInt(uid)),
                                (TdfTag::from_str_lossy("NAME"), TdfValue::String(name)),
                            ]),
                        ),
                        (
                            TdfTag::from_str_lossy("MATS"),
                            TdfValue::VarInt(now_unix_secs()),
                        ),
                    ]));
                }
            }
            let friend_list = TdfValue::Group(vec![
                (
                    TdfTag::from_str_lossy("INFO"),
                    TdfValue::Group(vec![
                        (
                            TdfTag::from_str_lossy("BOID"),
                            TdfValue::ObjectId(TdfObjectId {
                                component: COMP_ASSOCIATION,
                                entity_type: 1,
                                entity_id: 1,
                            }),
                        ),
                        (TdfTag::from_str_lossy("FLGS"), TdfValue::VarInt(0)),
                        (
                            TdfTag::from_str_lossy("LID"),
                            TdfValue::Group(vec![
                                (
                                    TdfTag::from_str_lossy("LNM"),
                                    TdfValue::String("friendList".into()),
                                ),
                                (TdfTag::from_str_lossy("TYPE"), TdfValue::VarInt(1)),
                            ]),
                        ),
                        (TdfTag::from_str_lossy("LMS"), TdfValue::VarInt(100)),
                    ]),
                ),
                (
                    TdfTag::from_str_lossy("LMEM"),
                    TdfValue::List {
                        elem_type: TdfType::Group,
                        items: members,
                    },
                ),
            ]);
            if req.command == CMD_ASSOC_GET_LISTS {
                w.field(
                    "LMAP",
                    &TdfValue::List {
                        elem_type: TdfType::Group,
                        items: vec![friend_list],
                    },
                );
            } else {
                w.field("LIST", &friend_list);
            }
        }
        _ => {}
    }

    (FireFrame::response(req, w.into_bytes()), Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attr_fields(pairs: &[(&str, &str)]) -> Vec<(TdfTag, TdfValue)> {
        let mut map = BTreeMap::new();
        for (k, v) in pairs {
            map.insert((*k).to_string(), (*v).to_string());
        }
        vec![(TdfTag::from_str_lossy("ATTR"), TdfValue::string_map(&map))]
    }

    #[test]
    fn extract_message_body_prefers_body_key() {
        let exact = attr_fields(&[("aaa", "meta"), ("body", "hello"), ("zzz", "extra")]);
        assert_eq!(extract_message_body(&exact), "hello");

        let ci = attr_fields(&[("aaa", "meta"), ("BODY", "hi")]);
        assert_eq!(extract_message_body(&ci), "hi");

        let single = attr_fields(&[("text", "only")]);
        assert_eq!(extract_message_body(&single), "only");

        let multi_no_body = attr_fields(&[("aaa", "first"), ("zzz", "second")]);
        assert_eq!(extract_message_body(&multi_no_body), "");
    }
}
