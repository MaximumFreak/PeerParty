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
            b"{\"requestId\":\"bad\",\"payload\":{\"x\":99999999999999999999}}".to_vec(),
        ),
    ];
    let paths = [
        "/",
        "/v1/account/authenticateorcreatev2",
        "/v1/info",
        "/v1/rpc?method=%ZZ",
        "/%ZZ/../..",
    ];
    for method in ["GET", "POST", "PUT", "DELETE"] {
        for path in paths {
            for (ct, body) in bodies {
                let req = Request {
                    method: method.into(),
                    path: path.into(),
                    headers: vec![
                        ("Host".into(), "pragma.example.test".into()),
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
