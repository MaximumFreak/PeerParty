use super::*;

#[test]
fn entity_crud_and_leaderboard_roundtrip() {
    let created = handle_message(
        "entity",
        "CREATE_ENTITY",
        &Json::obj(vec![
            ("entityType", Json::str("save_slot")),
            ("data", Json::obj(vec![("level", Json::int(3))])),
        ]),
    );
    assert_eq!(created.get("status").as_i64(), Some(200));
    let eid = created
        .get("data")
        .get_str("entityId")
        .expect("entityId")
        .to_string();

    let fetched = handle_message(
        "entity",
        "GET_ENTITY",
        &Json::obj(vec![("entityId", Json::str(&eid))]),
    );
    assert_eq!(
        fetched.get("data").get("data").get("level").as_i64(),
        Some(3)
    );

    let posted = handle_message(
        "leaderboard",
        "POST_SCORE_TO_LEADERBOARD",
        &Json::obj(vec![
            ("leaderboardId", Json::str("high_scores")),
            ("score", Json::int(9001)),
        ]),
    );
    assert_eq!(posted.get("status").as_i64(), Some(200));

    let page = handle_message(
        "leaderboard",
        "GET_GLOBAL_LEADERBOARD_PAGE",
        &Json::obj(vec![("leaderboardId", Json::str("high_scores"))]),
    );
    let rows = page.get("data").get("leaderboard").as_arr();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get("score").as_i64(), Some(9001));
    assert_eq!(page.get("data").get("social_leaderboard").as_arr(), rows);

    let missing = handle_message(
        "leaderboard",
        "GET_GLOBAL_LEADERBOARD_PAGE",
        &Json::obj(vec![("leaderboardId", Json::str("nonexistent_board"))]),
    );
    assert!(missing.get("data").get("leaderboard").as_arr().is_empty());
    assert!(
        missing
            .get("data")
            .get("social_leaderboard")
            .as_arr()
            .is_empty()
    );
}

#[test]
fn refuses_commerce_cloud_scripts() {
    for name in ["GrantEntitlements", "AwardPromoBonus", "CreditWallet"] {
        let res = handle_message(
            "script",
            "RUN",
            &Json::obj(vec![("scriptName", Json::str(name))]),
        );
        assert_eq!(res.get("status").as_i64(), Some(403));
    }
}
