#[test]
fn adversarial_http_inputs_do_not_panic() {
    peerparty_hook_rt::conformance::assert_handles_adversarial(
        "accelbyte.example.test",
        &[
            "/",
            "/iam/v3/oauth/token",
            "/session/v1/public/namespaces/ns/gamesessions",
            "/cloudsave/v1/namespaces/ns/users/me/records/k",
            "/lobby/v1/public/presence/namespaces/ns/users/me",
            "/%ZZ/../../etc/passwd?a=%FF",
        ],
        |req| crate::handle(req).0,
    );
}
