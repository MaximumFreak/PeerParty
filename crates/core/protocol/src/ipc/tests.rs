use super::*;

/// Lines come whole and without their ending; one longer than the limit, or cut
/// off by the end, ends the reading.
#[test]
fn lines_are_capped() {
    let mut r = std::io::Cursor::new(b"{\"t\":1}\r\nabc\n0123456789\nlast".to_vec());
    let mut line = Vec::new();
    assert!(read_line_capped(&mut r, &mut line, 8));
    assert_eq!(line, b"{\"t\":1}");
    assert!(read_line_capped(&mut r, &mut line, 8));
    assert_eq!(line, b"abc");
    assert!(
        !read_line_capped(&mut r, &mut line, 8),
        "a 10-byte line under an 8-byte cap"
    );
    let mut r = std::io::Cursor::new(b"last".to_vec());
    assert!(
        !read_line_capped(&mut r, &mut line, 8),
        "no newline at the end"
    );
    let mut r = std::io::Cursor::new(b"12345678\n".to_vec());
    assert!(read_line_capped(&mut r, &mut line, 8), "exactly the cap");
    assert!(!read_line_capped(&mut r, &mut line, 8), "the end");
}

/// Each notice's English is what the hook says today (hook/src/invite.rs), so logs
/// and the launcher's translations keep matching.
#[test]
fn notices_say_what_the_hook_said() {
    let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let cases = [
        (Notice::invite_sent(&names(&["Alex"])), "Invite sent", "To Alex".to_string()),
        (Notice::invite_sent(&names(&["Alex", "Sam", "Kim"])), "Invite sent", "To 3 players".into()),
        (Notice::nobody_to_invite(), "Nobody to invite", "No other player of this game is running on your network, or they're all with you already".into()),
        (Notice::already_together("Alex"), "Already playing together", "You're already in Alex's game".into()),
        (Notice::cant_join("Alex"), "Can't join", "Alex isn't in a game you can join yet".into()),
        (Notice::no_code_to_paste(), "No code to paste", "Copy the room code first, then try again".into()),
        (Notice::achievement("First steps"), "Achievement unlocked", "First steps".into()),
        (Notice::cant_invite(InviteBlock::HostFirst), "Can't invite", "Host or join a game first".into()),
        (
            Notice::join_asked(InviteBlock::LearnFirst),
            "A player asked to join you",
            "Invite someone once from the game's friends list first. After that, Invite and Join work here".into(),
        ),
        (Notice::text("Something", "happened"), "Something", "happened".into()),
    ];
    for (n, title, detail) in cases {
        assert_eq!((n.title().as_str(), n.detail()), (title, detail), "{n:?}");
        // And each comes back as it went.
        assert_eq!(
            HookMsg::from_line(&HookMsg::Note(n.clone()).to_line()),
            Some(HookMsg::Note(n.clone()))
        );
    }
    let english = |b: InviteBlock| b.english();
    assert_eq!(
        english(InviteBlock::Official(names(&["Photon", "PlayFab"]))),
        "This game's online play goes through Photon and PlayFab's own servers, which PeerParty can't invite through: use the game's own invites or room codes, or set it to PeerParty's own in this game's page in PeerParty (Advanced, Online services)"
    );
    assert_eq!(
        english(InviteBlock::PhotonRoom("ROOM1".into())),
        "This game has no invites: players on your network join your session from the game's own menu (room ROOM1)"
    );
    assert_eq!(
        english(InviteBlock::LayersOff(names(&["eos", "galaxy"]))),
        "Turned off for this game in PeerParty: eos, galaxy"
    );
    assert_eq!(
        english(InviteBlock::Unsupported(names(&["PlayFab Party", "Vivox"]))),
        "Not supported for this game yet: PeerParty can't hand it an invite through PlayFab Party or Vivox"
    );
    for b in [
        InviteBlock::Official(names(&["Photon"])),
        InviteBlock::OfficialServers,
        InviteBlock::PhotonRoom("R".into()),
        InviteBlock::LayersOff(names(&["steam"])),
        InviteBlock::Unsupported(names(&["Vivox"])),
        InviteBlock::LearnFirst,
        InviteBlock::HostFirst,
    ] {
        assert_eq!(InviteBlock::from_json(&b.to_json()), Some(b));
    }
    for c in NoticeCode::ALL {
        assert_eq!(NoticeCode::parse(c.as_str()), Some(c));
    }
    let n = Notice::join_in_browser("Alex");
    assert_eq!(Notice::from_json(&n.to_json()), n);
    assert_eq!(
        n.detail(),
        "This game joins a server only from its own server list: find Alex's game there"
    );
}

/// A note from an older hook (no code), or with a code this build doesn't know or
/// without its arguments, shows its English.
#[test]
fn notes_without_a_known_code_are_text() {
    let old = Json::parse(r#"{"t":"note","title":"Invite sent","detail":"To Alex"}"#).unwrap();
    assert_eq!(
        HookMsg::from_json(&old),
        Some(HookMsg::Note(Notice::text("Invite sent", "To Alex")))
    );
    let future =
        Json::parse(r#"{"t":"note","code":"from_the_future","title":"T","detail":"D"}"#).unwrap();
    assert_eq!(Notice::from_json(&future), Notice::text("T", "D"));
    let no_reason =
        Json::parse(r#"{"t":"note","code":"cant_invite","title":"Can't invite","detail":"why"}"#)
            .unwrap();
    assert_eq!(
        Notice::from_json(&no_reason),
        Notice::text("Can't invite", "why")
    );
    let n = Notice::from_json(
        &Json::parse(
            r#"{"t":"note","code":"cant_invite","reason":{"code":"layers_off","items":["steam"]}}"#,
        )
        .unwrap(),
    );
    assert_eq!(n.code, NoticeCode::CantInvite);
    assert_eq!(n.detail(), "Turned off for this game in PeerParty: steam");
    // Lists from the wire are bounded.
    let many = format!(
        r#"{{"code":"layers_off","items":[{}]}}"#,
        vec!["\"x\""; 1000].join(",")
    );
    assert!(
        matches!(InviteBlock::from_json(&Json::parse(&many).unwrap()), Some(InviteBlock::LayersOff(v)) if v.len() == MAX_ITEMS)
    );
}

#[test]
fn commands_round_trip() {
    let all = [
        HostMsg::Invite { to: None },
        HostMsg::Invite {
            to: Some("00aa".into()),
        },
        HostMsg::Accept { id: u64::MAX },
        HostMsg::Decline {
            id: 76561198012345679,
        },
        HostMsg::Paste,
        HostMsg::Copy {
            text: "ROOM1".into(),
        },
        HostMsg::Join {
            peer: "00aa".into(),
        },
        HostMsg::Block {
            peer: "00aa".into(),
        },
        HostMsg::Unblock {
            peer: "00aa".into(),
        },
        HostMsg::Mic { on: true },
        HostMsg::Mute {
            peer: "00aa".into(),
            on: false,
        },
        HostMsg::Set {
            key: "auto_accept".into(),
            value: "ask".into(),
        },
        HostMsg::Overlay {
            visible: true,
            why: Some("Shift+Tab".into()),
            pads_held: false,
        },
        HostMsg::Overlay {
            visible: false,
            why: None,
            pads_held: true,
        },
        HostMsg::PadsHeld { on: false },
        HostMsg::Hotkeys {
            vks: vec![0x09, 0x72],
        },
        HostMsg::Note {
            text: "overlay: hello".into(),
        },
        HostMsg::Frame {
            name: r"Local\peerparty-frame-1-00".into(),
        },
    ];
    for m in all {
        let line = m.to_line();
        assert!(!line.contains('\n'));
        assert_eq!(HostMsg::from_line(&line), Some(m), "{line}");
    }
    // What the launcher sends today reads the same.
    assert_eq!(
        HostMsg::from_line(r#"{"t":"invite","to":null}"#),
        Some(HostMsg::Invite { to: None })
    );
    assert_eq!(
        HostMsg::from_line(r#"{"t":"accept","id":12}"#),
        Some(HostMsg::Accept { id: 12 })
    );
    assert_eq!(
        HostMsg::from_line(r#"{"t":"accept","id":12.0}"#),
        Some(HostMsg::Accept { id: 12 }),
        "an older writer's float"
    );
    assert_eq!(
        HostMsg::from_line(r#"{"t":"overlay","visible":true,"why":"the game"}"#),
        Some(HostMsg::Overlay {
            visible: true,
            why: Some("the game".into()),
            pads_held: false
        })
    );
    assert_eq!(HostMsg::from_line(r#"{"t":"accept"}"#), None, "no id");
    assert_eq!(HostMsg::from_line(r#"{"t":"nothing"}"#), None);
    assert_eq!(HostMsg::from_line("not json"), None);
}

#[test]
fn hook_messages_round_trip() {
    let state = Json::parse(r#"{"t":"state","pid":4242,"me":{"id":"00aa","name":"Alex","slot":1},"pending":[{"id":18446744073709551615,"name":"Sam"}]}"#).unwrap();
    let m = HookMsg::from_json(&state).unwrap();
    let HookMsg::State(v) = &m else {
        panic!("{m:?}")
    };
    assert_eq!(
        v.get("pending").as_arr()[0].get("id").as_u64(),
        Some(u64::MAX)
    );
    assert_eq!(HookMsg::from_line(&m.to_line()), Some(m.clone()));
    // A state built without its `t` gets one, first.
    let bare = HookMsg::State(Json::obj(vec![("pid", Json::u64(1))]));
    assert_eq!(bare.to_line(), r#"{"t":"state","pid":1}"#);
    for m in [
        HookMsg::Open {
            page: "profile".into(),
            peer: Some("00aa".into()),
        },
        HookMsg::Open {
            page: "friends".into(),
            peer: None,
        },
        HookMsg::LocalSaves {
            service: "PlayFab".into(),
            path: r"C:\Users\Alex\AppData\Local\peerparty".into(),
        },
        HookMsg::Close,
        HookMsg::CursorLock { on: true },
        HookMsg::CursorHide { hidden: true },
        HookMsg::CursorShape { handle: 0x1_0003 },
        HookMsg::CursorShape { handle: 0 },
        HookMsg::Log("hello".into()),
    ] {
        assert_eq!(HookMsg::from_line(&m.to_line()), Some(m));
    }
    assert_eq!(
        HookMsg::from_line(r#"{"t":"open"}"#),
        Some(HookMsg::Open {
            page: "home".into(),
            peer: None
        })
    );
    assert_eq!(HookMsg::from_line(r#"{"t":"unknown"}"#), None);
}

fn surface() -> SurfaceMsg {
    SurfaceMsg {
        pid: 4242,
        generation: 3,
        textures: vec![0x2c4, 0x2c8, 0x2cc],
        content: 0x2d0,
        release: 0x2d4,
        width: 1920,
        height: 1080,
        format: 87,
        api: "d3d11".into(),
        color_space: 12,
        pixels: None,
        stride: 0,
    }
}

/// The split-screen messages: a copy's place, its input block and capture going down,
/// its frames' viewport and surface coming up.
#[test]
fn session_messages_round_trip() {
    use crate::session::{InputAssignment, InstanceId, InstanceSpec, PaneRect};
    let mut spec = InstanceSpec::solo(InstanceId(1), 1);
    spec.pane = Some(PaneRect {
        x: 960,
        y: 0,
        width: 960,
        height: 1080,
    });
    spec.virtual_width = Some(960);
    spec.virtual_height = Some(1080);
    spec.focus_spoof = true;
    spec.compositor_capture = true;
    spec.input_assignment = InputAssignment::Controller { index: 1 };
    for m in [
        HostMsg::Instance(spec.clone()),
        HostMsg::Instance(InstanceSpec::solo(InstanceId(0), 0)),
        HostMsg::InputShm {
            name: r"Local\peerparty-input-1-00".into(),
        },
        HostMsg::Capture {
            enabled: true,
            ring: Some(r"Local\peerparty-ring-1-00".into()),
            event: Some(r"Local\peerparty-frames-00".into()),
            pace: Some(r"Local\peerparty-pace-1-00".into()),
            pixels: false,
        },
        HostMsg::Capture {
            enabled: true,
            ring: Some("file:/run/user/1000/peerparty/ring-1-00".into()),
            event: None,
            pace: None,
            pixels: true,
        },
        HostMsg::Capture {
            enabled: true,
            ring: None,
            event: None,
            pace: None,
            pixels: false,
        },
        HostMsg::Capture {
            enabled: false,
            ring: None,
            event: None,
            pace: None,
            pixels: false,
        },
        HostMsg::DevicesChanged,
        HostMsg::WinInput(WinInput::MouseMove {
            x: 320,
            y: 240,
            buttons: 1,
        }),
        HostMsg::WinInput(WinInput::MouseButton {
            x: 100,
            y: 200,
            bit: 1,
            down: true,
            buttons: 1,
        }),
        HostMsg::WinInput(WinInput::MouseWheel {
            x: 100,
            y: 200,
            delta: -120,
            buttons: 0,
        }),
        HostMsg::WinInput(WinInput::Key {
            vk: 0x41,
            down: true,
        }),
    ] {
        let line = m.to_line();
        assert!(!line.contains('\n'));
        assert_eq!(HostMsg::from_line(&line), Some(m), "{line}");
    }
    assert_eq!(
        HostMsg::Capture {
            enabled: false,
            ring: None,
            event: None,
            pace: None,
            pixels: false
        }
        .to_line(),
        r#"{"t":"capture","enabled":false,"ring":null,"event":null,"pixels":false}"#
    );
    assert_eq!(
        HostMsg::InputShm { name: "x".into() }.to_line(),
        r#"{"t":"input_shm","name":"x"}"#
    );
    // The least a launcher writes, and what lacks what it needs.
    assert_eq!(
        HostMsg::from_line(r#"{"t":"instance","spec":{"id":2,"slot":1}}"#),
        Some(HostMsg::Instance(InstanceSpec::solo(InstanceId(2), 1)))
    );
    assert_eq!(
        HostMsg::from_line(r#"{"t":"capture"}"#),
        Some(HostMsg::Capture {
            enabled: false,
            ring: None,
            event: None,
            pace: None,
            pixels: false
        })
    );
    for bad in [
        r#"{"t":"instance"}"#,
        r#"{"t":"instance","spec":null}"#,
        r#"{"t":"instance","spec":{"slot":0}}"#,
        r#"{"t":"instance","spec":{"id":1,"slot":0,"pane":{"x":0}}}"#,
        r#"{"t":"instance","id":1,"slot":0}"#,
        r#"{"t":"input_shm"}"#,
        r#"{"t":"input_shm","name":7}"#,
    ] {
        assert_eq!(HostMsg::from_line(bad), None, "{bad}");
    }

    for m in [
        HookMsg::Viewport {
            width: 3840,
            height: 2160,
            hwnd: u64::MAX,
            api: "d3d12".into(),
        },
        HookMsg::Viewport {
            width: 1,
            height: 1,
            hwnd: 0,
            api: String::new(),
        },
        HookMsg::Surface(surface()),
        HookMsg::Surface(SurfaceMsg {
            textures: vec![u64::MAX; 3],
            width: u32::MAX,
            format: 0,
            api: String::new(),
            color_space: 0,
            ..surface()
        }),
        HookMsg::Surface(SurfaceMsg {
            textures: Vec::new(),
            content: 0,
            release: 0,
            format: 87,
            pixels: Some("/run/user/1000/peerparty/pixels-4242-3".into()),
            stride: 1920 * 4,
            ..surface()
        }),
        HookMsg::SurfaceCleared,
    ] {
        let line = m.to_line();
        assert_eq!(HookMsg::from_line(&line), Some(m), "{line}");
    }
    assert_eq!(
        HookMsg::Viewport {
            width: 1920,
            height: 1080,
            hwnd: 0x10a2e,
            api: "vulkan".into()
        }
        .to_line(),
        r#"{"t":"viewport","width":1920,"height":1080,"hwnd":68142,"api":"vulkan"}"#
    );
    // What an older or plainer hook leaves out has its default.
    assert_eq!(
        HookMsg::from_line(r#"{"t":"viewport","width":800,"height":600}"#),
        Some(HookMsg::Viewport {
            width: 800,
            height: 600,
            hwnd: 0,
            api: String::new()
        })
    );
    assert_eq!(
        HookMsg::from_line(
            r#"{"t":"surface","pid":9,"generation":1,"textures":[4,8,12],"content":16,"release":20,"width":2,"height":3}"#
        ),
        Some(HookMsg::Surface(SurfaceMsg {
            pid: 9,
            generation: 1,
            textures: vec![4, 8, 12],
            content: 16,
            release: 20,
            width: 2,
            height: 3,
            format: 0,
            api: String::new(),
            color_space: 0,
            pixels: None,
            stride: 0
        }))
    );
    for bad in [
        r#"{"t":"viewport"}"#,
        r#"{"t":"viewport","width":800}"#,
        r#"{"t":"viewport","width":-1,"height":600}"#,
        r#"{"t":"viewport","width":4294967296,"height":600}"#,
        r#"{"t":"viewport","width":800,"height":600,"hwnd":-5}"#,
        r#"{"t":"viewport","width":800,"height":600,"hwnd":"0x10"}"#,
        r#"{"t":"viewport","width":800.5,"height":600}"#,
        r#"{"t":"surface","width":2,"height":3}"#,
        r#"{"t":"surface","pid":9,"generation":1,"textures":[4,8],"content":16,"release":20,"width":2,"height":3}"#,
        r#"{"t":"surface","pid":9,"generation":1,"textures":[4,8,0],"content":16,"release":20,"width":2,"height":3}"#,
        r#"{"t":"surface","pid":9,"generation":1,"textures":[4,8,-12],"content":16,"release":20,"width":2,"height":3}"#,
        r#"{"t":"surface","pid":9,"generation":0,"textures":[4,8,12],"content":16,"release":20,"width":2,"height":3}"#,
        r#"{"t":"surface","pid":9,"generation":1,"textures":[4,8,12],"release":20,"width":2,"height":3}"#,
        r#"{"t":"surface","pid":9,"generation":1,"textures":[4,8,12],"content":16,"release":20,"width":0,"height":3}"#,
        r#"{"t":"surface","pid":9,"generation":1,"textures":[4,8,12],"content":16,"release":20,"width":2,"height":3,"format":"bgra"}"#,
        r#"{"t":"surface","generation":1,"textures":[4,8,12],"content":16,"release":20,"width":2,"height":3}"#,
        r#"{"t":"surface","pid":9,"generation":1,"textures":[4,8,12],"content":16,"release":20,"width":2,"height":3,"color_space":-1}"#,
        // Pixels: rows too short for their width, a format the compositor can't read, no path.
        r#"{"t":"surface","pid":9,"generation":1,"pixels":"/p","width":2,"height":3,"format":87,"stride":7}"#,
        r#"{"t":"surface","pid":9,"generation":1,"pixels":"/p","width":2,"height":3,"format":2,"stride":64}"#,
        r#"{"t":"surface","pid":9,"generation":1,"pixels":"","width":2,"height":3,"format":87,"stride":8}"#,
        r#"{"t":"surface","pid":9,"generation":1,"pixels":7,"width":2,"height":3,"format":87,"stride":8}"#,
    ] {
        assert_eq!(HookMsg::from_line(bad), None, "{bad}");
    }
}

#[test]
fn adversarial_ipc_lines_and_boundaries_reject_cleanly() {
    for bad in [
        "",
        "   ",
        "\n",
        "{",
        "[]",
        "null",
        "123",
        r#"{"t":123}"#,
        r#"{"t":"accept","id":-1}"#,
        r#"{"t":"accept","id":999999999999999999999999999999}"#,
        r#"{"t":"decline","id":"not-a-number"}"#,
        r#"{"t":"surface","pid":1,"generation":1,"textures":[1,2,3],"content":4,"release":5,"width":4294967296,"height":1}"#,
        r#"{"t":"viewport","width":1,"height":4294967296}"#,
        r#"{"t":"cursor_shape","handle":-1}"#,
        r#"{"t":"copy","text":42}"#,
        r#"{"t":"note","code":123}"#,
    ] {
        assert_eq!(HostMsg::from_line(bad), None, "HostMsg {bad}");
        if !bad.starts_with(r#"{"t":"note""#) && !bad.starts_with(r#"{"t":"copy""#) {
            assert_eq!(HookMsg::from_line(bad), None, "HookMsg {bad}");
        }
    }
    // Forgiving decoders default wrong-typed fields safely without panicking.
    assert_eq!(
        HostMsg::from_line(r#"{"t":"hotkeys","vks":"not-an-array"}"#),
        Some(HostMsg::Hotkeys { vks: Vec::new() }),
    );
    assert_eq!(
        HostMsg::from_line(r#"{"t":"overlay","visible":"yes"}"#),
        Some(HostMsg::Overlay {
            visible: false,
            why: None,
            pads_held: false,
        }),
    );
    // Truncated / non-UTF-8 bytes in read_line_capped stop cleanly.
    let mut r = std::io::Cursor::new(b"\xff\xfe\xfd\n".to_vec());
    let mut buf = Vec::new();
    assert!(read_line_capped(&mut r, &mut buf, 16));
    assert!(std::str::from_utf8(&buf).is_err());
    // Oversized line at exact cap + 1 is rejected.
    let mut over = std::io::Cursor::new(
        vec![b'a'; 17]
            .into_iter()
            .chain(Some(b'\n'))
            .collect::<Vec<_>>(),
    );
    assert!(!read_line_capped(&mut over, &mut buf, 16));
    // Notice / InviteBlock handle malformed JSON gracefully.
    let empty_obj = Json::obj(vec![]);
    assert_eq!(InviteBlock::from_json(&empty_obj), None);
    let n = Notice::from_json(&empty_obj);
    assert_eq!(n.code, NoticeCode::Text);
}

#[test]
fn hotkeys_are_bounded_to_max_hotkeys() {
    let vks: Vec<u32> = (1..=100).collect();
    let msg = HostMsg::from_json(&HostMsg::Hotkeys { vks }.to_json());
    match msg {
        Some(HostMsg::Hotkeys { vks }) => {
            assert_eq!(vks.len(), 64);
            assert_eq!(vks.first().copied(), Some(1));
            assert_eq!(vks.last().copied(), Some(64));
        }
        other => panic!("expected bounded Hotkeys, got {other:?}"),
    }
}

#[test]
fn win_input_to_line_matches_to_json_byte_for_byte() {
    let cases = [
        WinInput::MouseMove {
            x: 0,
            y: 0,
            buttons: 0,
        },
        WinInput::MouseMove {
            x: -320,
            y: 1080,
            buttons: 0b111,
        },
        WinInput::MouseMove {
            x: i32::MIN,
            y: i32::MAX,
            buttons: u32::MAX,
        },
        WinInput::MouseButton {
            x: -15,
            y: -240,
            bit: 1,
            down: true,
            buttons: 3,
        },
        WinInput::MouseButton {
            x: 1920,
            y: 1080,
            bit: 4,
            down: false,
            buttons: 0,
        },
        WinInput::MouseWheel {
            x: 640,
            y: -480,
            delta: -120,
            buttons: 2,
        },
        WinInput::MouseWheel {
            x: i32::MIN,
            y: i32::MAX,
            delta: i32::MIN,
            buttons: u32::MAX,
        },
        WinInput::Key {
            vk: 0x41,
            down: true,
        },
        WinInput::Key {
            vk: u8::MAX,
            down: false,
        },
    ];
    for ev in cases {
        let msg = HostMsg::WinInput(ev);
        assert_eq!(msg.to_line(), msg.to_json().to_string(), "{ev:?}");
        assert_eq!(HostMsg::from_line(&msg.to_line()), Some(msg));
    }
}
