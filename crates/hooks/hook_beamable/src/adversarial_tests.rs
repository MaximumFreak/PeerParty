#[test]
fn adversarial_http_inputs_do_not_panic() {
    peerparty_hook_rt::conformance::assert_handles_adversarial(
        "beamable.example.test",
        &[
            "/",
            "/basic/auth/token",
            "/basic/accounts/me",
            "/basic/lobbies?skip=-1&limit=999999",
            "/object/party/123/members",
            "/basic/realms/config",
            "/%ZZ/../../?q=%FF",
        ],
        |req| crate::handle(req).status,
    );
}
