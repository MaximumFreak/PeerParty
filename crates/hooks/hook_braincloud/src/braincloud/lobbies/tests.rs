use super::*;

#[test]
fn lobby_create_ready_settings_and_leave_lifecycle() {
    let created = handle_message(
        "CREATE_LOBBY",
        &Json::obj(vec![
            ("lobbyType", Json::str("coop4")),
            ("maxMembers", Json::int(4)),
        ]),
        "12345",
        "api.braincloudservers.com",
    );
    assert_eq!(created.get("status").as_i64(), Some(200));
    let lid = created
        .get("data")
        .get_str("lobbyId")
        .expect("lobbyId")
        .to_string();

    let ready = handle_message(
        "UPDATE_READY",
        &Json::obj(vec![
            ("lobbyId", Json::str(&lid)),
            ("isReady", Json::Bool(true)),
        ]),
        "12345",
        "api.braincloudservers.com",
    );
    assert_eq!(ready.get("status").as_i64(), Some(200));

    let data = handle_message(
        "GET_LOBBY_DATA",
        &Json::obj(vec![("lobbyId", Json::str(&lid))]),
        "12345",
        "api.braincloudservers.com",
    );
    assert_eq!(data.get("status").as_i64(), Some(200));
    assert_eq!(data.get("data").get_str("lobbyType"), Some("coop4"));

    let left = handle_message(
        "LEAVE_LOBBY",
        &Json::obj(vec![("lobbyId", Json::str(&lid))]),
        "12345",
        "api.braincloudservers.com",
    );
    assert_eq!(left.get("status").as_i64(), Some(200));
}

#[test]
fn create_honors_is_open_and_leave_reassigns_owner() {
    let created = handle_message(
        "CREATE_LOBBY",
        &Json::obj(vec![
            ("lobbyType", Json::str("private_room")),
            ("isOpen", Json::Bool(false)),
        ]),
        "12345",
        "api.braincloudservers.com",
    );
    assert_eq!(created.get("status").as_i64(), Some(200));
    assert_eq!(
        created.get("data").get("lobby").get("isOpen").as_bool(),
        Some(false)
    );
    let lid = created
        .get("data")
        .get_str("lobbyId")
        .expect("lobbyId")
        .to_string();
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies");
        if let Some(rec) = st.lobbies.get_mut(&lid) {
            rec.members.push(LobbyMember {
                profile_id: "bc-profile-peer2".to_string(),
                cx_id: "bc-cx-peer2".to_string(),
                name: "Peer2".to_string(),
                team: "all".to_string(),
                is_ready: false,
                extra: Json::obj(vec![]),
            });
        }
    }
    let left = handle_message(
        "LEAVE_LOBBY",
        &Json::obj(vec![("lobbyId", Json::str(&lid))]),
        "12345",
        "api.braincloudservers.com",
    );
    assert_eq!(left.get("status").as_i64(), Some(200));
    let data = handle_message(
        "GET_LOBBY_DATA",
        &Json::obj(vec![("lobbyId", Json::str(&lid))]),
        "12345",
        "api.braincloudservers.com",
    );
    assert_eq!(
        data.get("data").get_str("ownerProfileId"),
        Some("bc-profile-peer2")
    );
}

#[test]
fn missing_lobby_and_invalid_lan_signal_do_not_panic() {
    let missing = handle_message(
        "GET_LOBBY_DATA",
        &Json::obj(vec![("lobbyId", Json::str("does-not-exist"))]),
        "12345",
        "api.braincloudservers.com",
    );
    assert_eq!(missing.get("status").as_i64(), Some(404));

    let join_missing = handle_message(
        "JOIN_LOBBY",
        &Json::obj(vec![("lobbyId", Json::str("does-not-exist"))]),
        "12345",
        "api.braincloudservers.com",
    );
    assert_eq!(join_missing.get("status").as_i64(), Some(404));

    let unknown_op = handle_message(
        "NO_SUCH_LOBBY_OP",
        &Json::obj(vec![]),
        "12345",
        "api.braincloudservers.com",
    );
    assert_eq!(unknown_op.get("status").as_i64(), Some(404));

    // Malformed LAN signal payloads must be ignored safely.
    on_lan_signal(PeerId([1; 16]), &[]);
    on_lan_signal(PeerId([1; 16]), &[0xFF, 0xFE, 0x80]);
    on_lan_signal(PeerId([1; 16]), b"{truncated");
    on_lan_signal(PeerId([1; 16]), br#"{"lobbyId":"x","signalData":{}}"#);
}
