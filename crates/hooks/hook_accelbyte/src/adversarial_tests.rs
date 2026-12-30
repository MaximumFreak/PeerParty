#[test]
fn adversarial_http_inputs_do_not_panic() {
    peerparty_hook_rt::conformance::assert_handles_adversarial(
        "accelbyte.example.test",
        &[
            "/",
            "/iam/v3/oauth/token",
            "/iam/v3/public/namespaces/ns/users/me",
            "/session/v1/public/namespaces/ns/parties",
            "/session/v1/public/namespaces/ns/gamesessions?offset=-1&limit=9999999",
            "/lobby/v1/public/presence/namespaces/ns/users/me",
            "/%ZZ/../../etc/passwd?a=%FF",
        ],
        |req| crate::handle(req).0,
    );
}
