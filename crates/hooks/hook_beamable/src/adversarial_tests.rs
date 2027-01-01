#[test]
fn adversarial_http_inputs_do_not_panic() {
    peerparty_hook_rt::conformance::assert_handles_adversarial(
        "beamable.example.test",
        &[
            "/",
            "/basic/accounts/me",
            "/api/lobbies",
            "/api/parties",
            "/basic/realms/config",
            "/%ZZ/../../?q=%FF",
        ],
        |req| crate::handle(req).status,
    );
}
