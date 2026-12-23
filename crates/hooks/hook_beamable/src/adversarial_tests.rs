use crate::https::Request;

fn assert_handles_adversarial(host: &str, paths: &[&str]) {
    let bodies: &[(&str, Vec<u8>)] = &[
        ("application/json", Vec::new()),
        ("application/json", b"{truncated".to_vec()),
        ("application/json", b"[]".to_vec()),
        ("application/json", b"null".to_vec()),
        ("application/json", vec![0xFF, 0xFE, 0x00, 0x80]),
        (
            "application/x-www-form-urlencoded",
            b"a=%ZZ&b=&=c&%".to_vec(),
        ),
        ("application/octet-stream", vec![0xFF; 64]),
        (
            "application/json",
            b"{\"x\":9999999999999999999999999999999}".to_vec(),
        ),
    ];
    for method in ["GET", "POST", "PUT", "DELETE", "PATCH"] {
        for path in paths {
            for (ct, body) in bodies {
                let req = Request {
                    method: method.into(),
                    path: (*path).into(),
                    headers: vec![
                        ("Host".into(), host.into()),
                        ("Content-Type".into(), (*ct).into()),
                    ],
                    body: body.clone(),
                };
                let resp = crate::handle(&req);
                assert!(
                    (100..600).contains(&resp.status),
                    "unexpected status {} for {method} {path} ({ct})",
                    resp.status
                );
            }
        }
    }
}

#[test]
fn adversarial_http_inputs_do_not_panic() {
    assert_handles_adversarial(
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
    );
}
