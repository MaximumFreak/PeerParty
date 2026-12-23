use crate::https::Request;

#[test]
fn adversarial_http_inputs_do_not_panic() {
    let bodies: &[(&str, Vec<u8>)] = &[
        ("application/json", Vec::new()),
        ("application/json", b"{truncated".to_vec()),
        ("application/json", b"[]".to_vec()),
        ("application/json", b"null".to_vec()),
        ("application/json", vec![0xFF, 0xFE, 0x00, 0x80]),
        ("application/x-www-form-urlencoded", b"token=%ZZ&%".to_vec()),
        ("application/octet-stream", vec![0xAA; 64]),
        (
            "application/json",
            b"{\"min_size\":-1,\"max_size\":999999999999}".to_vec(),
        ),
    ];
    let paths = [
        "/",
        "/v2/account/authenticate/device",
        "/v2/account",
        "/v2/match?limit=-1&min_size=abc",
        "/v2/storage?cursor=%ZZ",
        "/v2/rpc/unknown_fn",
        "/%ZZ/../..",
    ];
    for method in ["GET", "POST", "PUT", "DELETE"] {
        for path in paths {
            for (ct, body) in bodies {
                let req = Request {
                    method: method.into(),
                    path: path.into(),
                    headers: vec![
                        ("Host".into(), "nakama.example.test".into()),
                        ("Content-Type".into(), (*ct).into()),
                    ],
                    body: body.clone(),
                };
                let resp = crate::handle(&req);
                assert!((100..600).contains(&resp.0));
            }
        }
    }
}
