//! Unit tests for the Vivox x64 stand-in.

use std::collections::{HashMap, HashSet};

use peerparty_core::PeerId;

use crate::voice;

use super::abi::*;
use super::math::*;
use super::session::{Remote, Session, State, fill_devices};
use super::{alloc_req, req, take_owned_req};

const POSITIONAL: &str = "sip:confctl-d-dish1234-dev.lobbyABC.0f7c3c43-0d1d-4b6e-9a3e-1f2b3c4d5e6f!p-32-1-1.000-1@mtu1xp.vivox.com";

#[test]
fn positional_properties_come_from_the_uri() {
    let p = props_of(POSITIONAL).unwrap();
    assert_eq!(
        p,
        Props {
            audible: 32.0,
            conversational: 1.0,
            rolloff: 1.0,
            model: 1
        }
    );
    assert!(props_of("sip:confctl-g-dish1234-dev.lobbyABC@mtu1xp.vivox.com").is_none());
    assert!(props_of("sip:confctl-d-x.y!p-1-2-3@d").is_none());
}

#[test]
fn rooms_ignore_positional_properties_and_accounts_get_unitys_uri() {
    assert_eq!(
        room_of(POSITIONAL),
        "vivox:sip:confctl-d-dish1234-dev.lobbyABC.0f7c3c43-0d1d-4b6e-9a3e-1f2b3c4d5e6f@mtu1xp.vivox.com"
    );
    assert_eq!(room_of("sip:confctl-g-a.b@d"), "vivox:sip:confctl-g-a.b@d");
    assert_eq!(domain_of(POSITIONAL), "mtu1xp.vivox.com");
    assert_eq!(
        account_uri(
            ".dish1234-dev.a1456ddca99c0f11f3715476e228.",
            "mtu1xp.vivox.com"
        ),
        "sip:.dish1234-dev.a1456ddca99c0f11f3715476e228.@mtu1xp.vivox.com"
    );
    assert_eq!(account_uri("sip:.i.n.@d", "other"), "sip:.i.n.@d");
    assert_eq!(account_name_of("sip:.i.n.@d"), ".i.n.");
}

#[test]
fn the_fade_models_are_full_near_and_silent_past_the_audible_distance() {
    let inv = Props {
        audible: 32.0,
        conversational: 1.0,
        rolloff: 1.0,
        model: 1,
    };
    assert_eq!(fade(&inv, 0.5), 1.0);
    assert!((fade(&inv, 2.0) - 0.5).abs() < 1e-9);
    assert!((fade(&inv, 31.0) - 1.0 / 31.0).abs() < 1e-9);
    assert_eq!(fade(&inv, 33.0), 0.0);
    let lin = Props { model: 2, ..inv };
    assert!((fade(&lin, 16.5) - 0.5).abs() < 1e-9);
    assert_eq!(fade(&lin, 32.0), 0.0);
    let exp = Props {
        model: 3,
        rolloff: 2.0,
        ..inv
    };
    assert!((fade(&exp, 2.0) - 0.25).abs() < 1e-9);
    assert_eq!(fade(&inv, f64::NAN), 0.0);
}

/// Unity's axes: x right, y up, z forward.
#[test]
fn speakers_pan_by_where_the_listener_faces() {
    let (o, fwd, up) = ([0.0; 3], [0.0, 0.0, 1.0], [0.0, 1.0, 0.0]);
    assert!(
        (pan(o, fwd, up, [5.0, 0.0, 0.0]) - 1.0).abs() < 1e-9,
        "to the right"
    );
    assert!(
        (pan(o, fwd, up, [-5.0, 0.0, 0.0]) + 1.0).abs() < 1e-9,
        "to the left"
    );
    assert!(pan(o, fwd, up, [0.0, 0.0, 5.0]).abs() < 1e-9, "ahead");
    assert!(pan(o, fwd, up, [0.0, 0.0, -5.0]).abs() < 1e-9, "behind");
    assert!(
        (pan(o, fwd, up, [1.0, 0.0, 1.0]) - 0.5f64.sqrt()).abs() < 1e-9,
        "ahead and right"
    );
    // Turned to face +x (right of the world): a speaker at -z is now to the right.
    assert!((pan(o, [1.0, 0.0, 0.0], up, [0.0, 0.0, -3.0]) - 1.0).abs() < 1e-9);
    // Panning off (at = up), unknown facing, or on top of the listener: the middle.
    assert_eq!(pan(o, up, up, [5.0, 0.0, 0.0]), 0.0);
    assert_eq!(pan(o, [0.0; 3], [0.0; 3], [5.0, 0.0, 0.0]), 0.0);
    assert_eq!(pan(o, fwd, up, o), 0.0);
}

#[test]
fn device_lists_lead_with_vivoxs_defaults_and_point_at_the_devices() {
    let ep = |id: &str, name: &str| voice::Endpoint {
        id: id.into(),
        name: name.into(),
    };
    let side = voice::Side {
        list: vec![ep("{a}", "Speakers"), ep("{b}", "Headset")],
        system: Some("{a}".into()),
        communications: Some("{b}".into()),
    };
    let entry = |o: &Out, off: usize| {
        // SAFETY: `o.p` is a live message buffer populated by `fill_devices`.
        unsafe {
            let d = rd_ptr(o.p, off);
            (rd_str(d, DEVICE_ID), rd_i32(d, DEVICE_TYPE))
        }
    };
    let mut o = Out::new(MSG_RESPONSE);
    fill_devices(&mut o, &side, &voice::Choice::System);
    // SAFETY: `o.p` is a live message buffer populated by `fill_devices` with 4 devices.
    unsafe {
        assert_eq!(rd_i32(o.p, DEVICES_COUNT), 4);
        let list = rd_ptr(o.p, DEVICES_LIST);
        let keys: Vec<String> = (0..4)
            .map(|i| rd_str(rd_ptr(list, i * 8), DEVICE_ID))
            .collect();
        assert_eq!(keys, [DEFAULT_SYSTEM, DEFAULT_COMMUNICATION, "{a}", "{b}"]);
        assert_eq!(rd_str(rd_ptr(list, 24), DEVICE_NAME), "Headset");
    }
    assert_eq!(
        entry(&o, DEVICES_CURRENT),
        (DEFAULT_SYSTEM.into(), DEVICE_DEFAULT_SYSTEM)
    );
    assert_eq!(
        entry(&o, DEVICES_EFFECTIVE),
        ("{a}".into(), DEVICE_SPECIFIC)
    );
    assert_eq!(entry(&o, DEVICES_DEFAULT), ("{a}".into(), DEVICE_SPECIFIC));
    assert_eq!(
        entry(&o, DEVICES_DEFAULT_COMMUNICATION),
        ("{b}".into(), DEVICE_SPECIFIC)
    );
    o.free();
    // A device chosen by its key, and one that went away (the communications default plays).
    let mut o = Out::new(MSG_RESPONSE);
    fill_devices(&mut o, &side, &choice_of("{a}"));
    assert_eq!(entry(&o, DEVICES_CURRENT).0, "{a}");
    o.free();
    let mut o = Out::new(MSG_RESPONSE);
    fill_devices(&mut o, &side, &choice_of("{gone}"));
    assert_eq!(entry(&o, DEVICES_CURRENT).0, DEFAULT_COMMUNICATION);
    assert_eq!(entry(&o, DEVICES_EFFECTIVE).0, "{b}");
    o.free();
    assert_eq!(
        choice_of(DEFAULT_COMMUNICATION),
        voice::Choice::Communications
    );
    assert_eq!(choice_of(""), voice::Choice::System);
}

#[test]
fn hellos_and_positions_round_trip() {
    assert_eq!(
        parse_hello(&hello(".i.n.", "Timber")),
        Some((".i.n.".into(), "Timber".into()))
    );
    assert_eq!(
        parse_hello(&hello(".i.n.", "")),
        Some((".i.n.".into(), "".into()))
    );
    assert_eq!(parse_hello(b"H"), None);
    assert_eq!(parse_hello(b"P123"), None);
    assert_eq!(
        parse_position(&position_msg([1.0, -2.5, 3.0])),
        Some([1.0, -2.5, 3.0])
    );
    assert_eq!(parse_position(&position_msg([f64::NAN, 0.0, 0.0])), None);
    assert_eq!(parse_position(b"P"), None);
    assert!((distance([0.0, 0.0, 0.0], [3.0, 4.0, 0.0]) - 5.0).abs() < 1e-9);
}

#[test]
fn built_messages_carry_their_fields() {
    let mut e = Out::event(evt::PARTICIPANT_ADDED);
    e.str(PART_URI, "sip:.i.n.@d")
        .i32(PART_ADDED_CURRENT_USER, 1);
    // SAFETY: `e.p` is a live `MSG_SIZE`-byte event buffer populated above.
    unsafe {
        assert_eq!(rd_i32(e.p, MSG_TYPE), MSG_EVENT);
        assert_eq!(rd_i32(e.p, EVT_TYPE), evt::PARTICIPANT_ADDED);
        assert_eq!(rd_str(e.p, PART_URI), "sip:.i.n.@d");
        assert_eq!(rd_i32(e.p, PART_ADDED_CURRENT_USER), 1);
    }
    e.free();
}

#[test]
fn only_peerparty_allocated_requests_are_freed_with_responses() {
    let mut s = State::default();

    // A request PeerParty allocated transfers ownership to the response once.
    let mine = alloc_req(req::CONNECTOR_INITIATE_SHUTDOWN);
    assert_ne!(mine, 0);
    let (outs, _) = s.handle(mine, req::CONNECTOR_INITIATE_SHUTDOWN, None);
    assert_eq!(outs.len(), 1);
    // SAFETY: `outs[0].p` is a live response buffer returned by `State::handle`.
    assert_eq!(unsafe { rd_ptr(outs[0].p, RESP_REQUEST) }, mine);
    assert!(outs[0].owned.contains(&mine));
    assert!(!take_owned_req(mine), "already transferred to Out");
    for o in outs {
        o.free();
    }

    // A request from an unintercepted real-DLL creator (not on the process heap)
    // stays referenced on the response without being added to `Out::owned`.
    let mut foreign = [0u8; REQ_SIZE];
    let fp = foreign.as_mut_ptr() as usize;
    let (outs, _) = s.handle(fp, 999, None);
    assert_eq!(outs.len(), 1);
    // SAFETY: `outs[0].p` is a live response buffer returned by `State::handle`.
    assert_eq!(unsafe { rd_ptr(outs[0].p, RESP_REQUEST) }, fp);
    assert!(!outs[0].owned.contains(&fp));
    for o in outs {
        o.free();
    }

    // An unissued PeerParty request is freed once by `take_owned_req`.
    let unissued = alloc_req(req::CONNECTOR_INITIATE_SHUTDOWN);
    assert!(take_owned_req(unissued));
    heap_free(unissued);
    assert!(!take_owned_req(unissued));
}

#[test]
fn join_without_account_returns_error_and_volume_and_3d_position_guards_hold() {
    let mut s = State::default();

    // Joining a session for an account that is not logged in returns E_NO_EXIST.
    let req = alloc_req(req::SESSIONGROUP_ADD_SESSION);
    let acct = heap_str("missing-acct");
    let sess_h = heap_str("sess-1");
    let uri = heap_str("sip:confctl-g-a.b@d");
    // SAFETY: `req` is a live `REQ_SIZE`-byte buffer allocated by `alloc_req`.
    unsafe {
        wr_ptr(req, ADD_ACCOUNT, acct);
        wr_ptr(req, ADD_SESSION, sess_h);
        wr_ptr(req, ADD_URI, uri);
    }
    let (outs, _) = s.handle(req, req::SESSIONGROUP_ADD_SESSION, None);
    assert_eq!(outs.len(), 1);
    // SAFETY: `outs[0].p` is a live response buffer returned by `State::handle`.
    assert_eq!(unsafe { rd_i32(outs[0].p, RESP_RETURN_CODE) }, 1);
    // SAFETY: `outs[0].p` is a live response buffer returned by `State::handle`.
    assert_eq!(unsafe { rd_i32(outs[0].p, RESP_STATUS_CODE) }, E_NO_EXIST);
    for o in outs {
        o.free();
    }
    heap_free(acct);
    heap_free(sess_h);
    heap_free(uri);

    // Non-finite 3D coordinates do not overwrite valid coordinates or dirty position.
    let peer = PeerId([7; 16]);
    let sess = Session {
        handle: "sess-1".into(),
        group: "grp-1".into(),
        me: "sip:.i.me.@d".into(),
        account: "acct-1".into(),
        uri: POSITIONAL.into(),
        room: room_of(POSITIONAL),
        domain: "d".into(),
        props: props_of(POSITIONAL),
        audio: true,
        text: false,
        volume: 0,
        remotes: HashMap::from([(
            peer,
            Remote {
                uri: "sip:.i.peer.@d".into(),
                name: ".i.peer.".into(),
                position: None,
                speaking: false,
                muted: false,
                volume: 50,
            },
        )]),
        greeted: HashSet::new(),
        self_speaking: false,
        speaker: Some([1.0, 2.0, 3.0]),
        listener: Some([0.0, 0.0, 0.0]),
        facing: Some(([0.0, 0.0, 1.0], [0.0, 1.0, 0.0])),
        position_dirty: false,
        position_sent: None,
    };
    s.sessions.insert("sess-1".into(), sess);

    let pos_req = alloc_req(req::SESSION_SET_3D_POSITION);
    let h_str = heap_str("sess-1");
    // SAFETY: `pos_req` is a live `REQ_SIZE`-byte buffer allocated by `alloc_req`.
    unsafe {
        wr_ptr(pos_req, POS_SESSION, h_str);
        wr_f64(pos_req, POS_SPEAKER, f64::NAN);
        wr_f64(pos_req, POS_LISTENER, f64::INFINITY);
    }
    for o in s.handle(pos_req, req::SESSION_SET_3D_POSITION, None).0 {
        o.free();
    }
    let sess = s.sessions.get("sess-1").expect("session present");
    assert_eq!(sess.speaker, Some([1.0, 2.0, 3.0]));
    assert_eq!(sess.listener, Some([0.0, 0.0, 0.0]));
    assert!(!sess.position_dirty);

    // Setting a participant's volume emits PARTICIPANT_UPDATED with the new volume.
    let vol_req = alloc_req(req::SESSION_SET_PARTICIPANT_VOLUME_FOR_ME);
    let peer_uri = heap_str("sip:.i.peer.@d");
    // SAFETY: `vol_req` is a live `REQ_SIZE`-byte buffer allocated by `alloc_req`.
    unsafe {
        wr_ptr(vol_req, VOLUME_FOR_ME_SESSION, h_str);
        wr_ptr(vol_req, VOLUME_FOR_ME_URI, peer_uri);
        wr_i32(vol_req, VOLUME_FOR_ME_VOLUME, 75);
    }
    let (outs, _) = s.handle(vol_req, req::SESSION_SET_PARTICIPANT_VOLUME_FOR_ME, None);
    assert_eq!(outs.len(), 2);
    assert_eq!(
        // SAFETY: `outs[1].p` is a live event buffer returned by `State::handle`.
        unsafe { rd_i32(outs[1].p, EVT_TYPE) },
        evt::PARTICIPANT_UPDATED
    );
    // SAFETY: `outs[1].p` is a live event buffer returned by `State::handle`.
    assert_eq!(unsafe { rd_i32(outs[1].p, PART_UPDATED_VOLUME) }, 75);
    for o in outs {
        o.free();
    }
    heap_free(h_str);
    heap_free(peer_uri);
}

#[test]
fn parse_hello_and_block_matching_normalize_account_names() {
    assert_eq!(parse_hello(b"H.i.n.\0x\nTimber"), None);
    assert_eq!(parse_hello(b"H.i.n.\nTim\0ber"), None);
    assert_eq!(parse_hello(b"H.i.n.\r\nTimber"), None);
    assert_eq!(parse_hello(b"H .i.n. \nTimber"), None);
    assert_eq!(parse_hello(b"H@domain\nTimber"), None);
    assert_eq!(parse_hello(b"Hsip:@domain\nTimber"), None);

    // A peer introducing itself with a full SIP URI or embedded `@` still matches
    // `State::blocked` populated via `ACCOUNT_CONTROL_COMMUNICATIONS`.
    let mut s = State::default();
    for raw_name in ["sip:.i.peer.@d", ".i.peer.@extra"] {
        let (name, _) = parse_hello(&hello(raw_name, "Peer")).expect("valid hello");
        let uri = account_uri(&name, "d");
        let req = alloc_req(req::ACCOUNT_CONTROL_COMMUNICATIONS);
        let uri_c = heap_str(&uri);
        // SAFETY: `req` is a live `REQ_SIZE`-byte buffer allocated by `alloc_req`.
        unsafe {
            wr_i32(req, COMMS_OPERATION, COMMS_BLOCK);
            wr_ptr(req, COMMS_USER_URIS, uri_c);
        }
        for o in s.handle(req, req::ACCOUNT_CONTROL_COMMUNICATIONS, None).0 {
            o.free();
        }
        heap_free(uri_c);
        assert!(
            s.blocked.contains(&account_name_of(&name)),
            "block list must match {raw_name}"
        );
        s.blocked.clear();
    }
}

#[test]
fn uri_and_channel_helpers_parse_domains_accounts_and_rooms() {
    assert_eq!(domain_of("sip:.i.user.@vdx5.vivox.com"), "vdx5.vivox.com");
    assert_eq!(domain_of("no-at-sign"), "");

    assert_eq!(account_uri(".i.user.", "d"), "sip:.i.user.@d");
    assert_eq!(account_uri("sip:.i.user.@other", "d"), "sip:.i.user.@other");
    assert_eq!(account_name_of("sip:.i.user.@d"), ".i.user.");
    assert_eq!(account_name_of(".i.user.@d"), ".i.user.");

    assert_eq!(
        room_of("sip:confctl-d-room!p-32-1-1.000-1@d"),
        format!("{ROOM_PREFIX}sip:confctl-d-room@d")
    );
    assert_eq!(
        room_of("sip:confctl-g-room@d"),
        format!("{ROOM_PREFIX}sip:confctl-g-room@d")
    );

    assert_eq!(choice_of(""), voice::Choice::System);
    assert_eq!(choice_of(DEFAULT_SYSTEM), voice::Choice::System);
    assert_eq!(
        choice_of(DEFAULT_COMMUNICATION),
        voice::Choice::Communications
    );
    assert_eq!(
        choice_of("{dev-1}"),
        voice::Choice::Device("{dev-1}".into())
    );
}

#[test]
fn props_of_and_fade_cover_all_models_and_bounds() {
    let p = props_of("sip:confctl-d-room!p-32-2-1.000-1@d").expect("valid props");
    assert_eq!(p.audible, 32.0);
    assert_eq!(p.conversational, 2.0);
    assert_eq!(p.rolloff, 1.0);
    assert_eq!(p.model, 1);

    // Non-positional or malformed URIs return None.
    assert_eq!(props_of("sip:confctl-g-room!p-32-2-1.0-1@d"), None);
    assert_eq!(props_of("sip:confctl-d-room@d"), None);
    assert_eq!(props_of("sip:confctl-d-room!p-32-2-1.0@d"), None);
    assert_eq!(props_of("sip:confctl-d-room!p-xx-2-1.0-1@d"), None);

    // Inverse (model 1), linear (model 2), exponential (model 3).
    assert!((fade(&p, 0.5) - 1.0).abs() < 1e-6);
    assert!((fade(&p, 2.0) - 1.0).abs() < 1e-6);
    assert!((fade(&p, 4.0) - 0.5).abs() < 1e-6);
    assert_eq!(fade(&p, 32.1), 0.0);
    assert_eq!(fade(&p, f64::NAN), 0.0);
    assert_eq!(fade(&p, f64::INFINITY), 0.0);

    let linear = Props { model: 2, ..p };
    assert!((fade(&linear, 17.0) - 0.5).abs() < 1e-6);

    let exp = Props {
        model: 3,
        rolloff: 2.0,
        ..p
    };
    assert!((fade(&exp, 4.0) - 0.25).abs() < 1e-6);
}

#[test]
fn pan_3d_handles_left_right_center_and_degenerate_vectors() {
    let listener = [0.0, 0.0, 0.0];
    let at = [0.0, 0.0, 1.0];
    let up = [0.0, 1.0, 0.0];

    assert!((pan(listener, at, up, [5.0, 0.0, 0.0]) - 1.0).abs() < 1e-6);
    assert!((pan(listener, at, up, [-5.0, 0.0, 0.0]) + 1.0).abs() < 1e-6);
    assert!(pan(listener, at, up, [0.0, 0.0, 5.0]).abs() < 1e-6);
    assert_eq!(pan(listener, at, up, listener), 0.0);
    // Degenerate at == up disables panning cleanly.
    assert_eq!(pan(listener, up, up, [5.0, 0.0, 0.0]), 0.0);
}

#[test]
fn position_msg_round_trips_and_rejects_bad_packets() {
    let pos = [1.25, -2.5, 42.75];
    let msg = position_msg(pos);
    assert_eq!(msg.len(), 25);
    assert_eq!(parse_position(&msg), Some(pos));

    assert_eq!(parse_position(&[]), None);
    assert_eq!(parse_position(&msg[..24]), None);
    let mut wrong_tag = msg.clone();
    wrong_tag[0] = HELLO;
    assert_eq!(parse_position(&wrong_tag), None);

    assert_eq!(parse_position(&position_msg([f64::NAN, 0.0, 0.0])), None);
    assert_eq!(
        parse_position(&position_msg([0.0, f64::INFINITY, 0.0])),
        None
    );
    assert_eq!(
        parse_position(&position_msg([0.0, 0.0, f64::NEG_INFINITY])),
        None
    );
}

#[test]
fn parse_hello_enforces_length_and_format_bounds() {
    assert_eq!(
        parse_hello(&hello(".i.alice.", "Alice")),
        Some((".i.alice.".into(), "Alice".into()))
    );
    assert_eq!(
        parse_hello(b"H.i.alice."),
        Some((".i.alice.".into(), String::new()))
    );
    assert_eq!(parse_hello(b""), None);
    assert_eq!(parse_hello(b"X.i.alice.\nAlice"), None);
    assert_eq!(parse_hello(b"H\nAlice"), None);
    assert_eq!(parse_hello(&[HELLO, 0xFF, 0xFE]), None);

    let long_name = "a".repeat(257);
    assert_eq!(parse_hello(&hello(&long_name, "ok")), None);
    let long_display = "b".repeat(257);
    assert_eq!(parse_hello(&hello(".i.alice.", &long_display)), None);
}

#[test]
fn block_unblock_and_clear_communications_update_state() {
    let mut s = State::default();
    let issue_comms = |st: &mut State, op: i32, uris: &str| -> String {
        let req = alloc_req(req::ACCOUNT_CONTROL_COMMUNICATIONS);
        let uri_c = heap_str(uris);
        // SAFETY: `req` is a live `REQ_SIZE`-byte buffer allocated by `alloc_req`.
        unsafe {
            wr_i32(req, COMMS_OPERATION, op);
            wr_ptr(req, COMMS_USER_URIS, uri_c);
        }
        let (outs, _) = st.handle(req, req::ACCOUNT_CONTROL_COMMUNICATIONS, None);
        let blocked = outs
            .first()
            .map(|r| {
                // SAFETY: `r.p` is a live response buffer populated by `handle_control_comms`.
                unsafe { rd_str(r.p, COMMS_RESP_BLOCKED_URIS) }
            })
            .unwrap_or_default();
        for o in outs {
            o.free();
        }
        heap_free(uri_c);
        blocked
    };

    let r1 = issue_comms(&mut s, COMMS_BLOCK, "sip:.i.p1.@d\nsip:.i.p2.@d");
    assert!(s.blocked.contains(".i.p1."));
    assert!(s.blocked.contains(".i.p2."));
    assert_eq!(r1, s.blocked_uris());

    // Blocking an additional URI must return the full blocked set, not just the input.
    let r2 = issue_comms(&mut s, COMMS_BLOCK, "sip:.i.p3.@d");
    assert!(r2.contains(".i.p1.") && r2.contains(".i.p2.") && r2.contains(".i.p3."));
    assert_eq!(r2, s.blocked_uris());

    // Unblocking must return the remaining blocked set, not the unblocked input URI.
    let r3 = issue_comms(&mut s, COMMS_UNBLOCK, "sip:.i.p1.@d");
    assert!(!s.blocked.contains(".i.p1."));
    assert!(s.blocked.contains(".i.p2."));
    assert!(!r3.contains(".i.p1.") && r3.contains(".i.p2.") && r3.contains(".i.p3."));
    assert_eq!(r3, s.blocked_uris());

    let r4 = issue_comms(&mut s, COMMS_CLEAR, "");
    assert!(r4.contains(".i.p2.") && r4.contains(".i.p3."));
    assert!(s.blocked.is_empty());
}

#[test]
fn pump_handles_zero_one_and_multiple_sessions() {
    use super::session::{Account, pump};

    let mut s = State::default();
    // 0 sessions: returns immediately without queueing events.
    assert!(pump(&mut s).is_empty());
    assert!(s.queue.is_empty());

    let mk_session = |handle: &str, acct: &str, room: &str| Session {
        handle: handle.into(),
        group: "g".into(),
        me: "sip:.i.a1.@d".into(),
        account: acct.into(),
        uri: "sip:confctl-g-a.b@d".into(),
        room: room.into(),
        domain: "d".into(),
        props: None,
        audio: true,
        text: false,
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
    s.accounts.insert(
        "a1".into(),
        Account {
            name: ".i.a1.".into(),
            display: "A1".into(),
        },
    );

    // 1 session: drains its room directly without allocating a HashMap.
    s.sessions
        .insert("s1".into(), mk_session("s1", "a1", "vivox:r1"));
    assert!(pump(&mut s).is_empty());

    // 2 sessions sharing a room: both drain cleanly through the shared HashMap path.
    s.sessions
        .insert("s2".into(), mk_session("s2", "a1", "vivox:r1"));
    assert!(pump(&mut s).is_empty());
}

#[test]
fn queue_cap_drops_oldest_and_prune_taken_frees_expired() {
    use std::time::{Duration, Instant};

    use super::session::{FREE_AFTER, MAX_QUEUE_LEN};

    let mut s = State::default();
    let total = MAX_QUEUE_LEN + 5;
    for _ in 0..total {
        s.push_queue(Out::event(evt::AUDIO_DEVICE_HOT_SWAP));
    }
    assert_eq!(s.queue.len(), MAX_QUEUE_LEN);

    let now = Instant::now();
    let expired = now
        .checked_sub(FREE_AFTER + Duration::from_secs(1))
        .unwrap_or(now);
    s.taken
        .push_back((expired, Out::event(evt::AUDIO_DEVICE_HOT_SWAP)));
    s.taken
        .push_back((now, Out::event(evt::AUDIO_DEVICE_HOT_SWAP)));
    s.prune_taken(now);
    if expired != now {
        assert_eq!(s.taken.len(), 1);
    }

    for o in s.queue.drain(..) {
        o.free();
    }
    for (_, o) in s.taken.drain(..) {
        o.free();
    }
}
