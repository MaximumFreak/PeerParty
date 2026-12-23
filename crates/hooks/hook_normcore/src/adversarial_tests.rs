use crate::https::Request;

#[test]
fn adversarial_http_inputs_do_not_panic() {
    let bodies: &[(&str, Vec<u8>)] = &[
        ("application/json", Vec::new()),
        ("application/json", b"{truncated".to_vec()),
        ("application/json", b"[]".to_vec()),
        ("application/json", vec![0xFF, 0xFE, 0x00, 0x80]),
        ("application/octet-stream", vec![0xFF; 64]),
        (
            "application/json",
            b"{\"appKey\":123,\"roomName\":null}".to_vec(),
        ),
    ];
    let paths = [
        "/",
        "/v2/rooms",
        "/v2/rooms/connect?name=%ZZ",
        "/v1/auth/login",
        "/%ZZ/../..",
    ];
    for method in ["GET", "POST", "PUT", "DELETE"] {
        for path in paths {
            for (ct, body) in bodies {
                let req = Request {
                    method: method.into(),
                    path: path.into(),
                    headers: vec![
                        ("Host".into(), "normcore.example.test".into()),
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
