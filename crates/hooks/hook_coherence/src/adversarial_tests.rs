use crate::coherence::rs::{TendHeader, parse_connect_info};
use crate::https::Request;

#[test]
fn adversarial_http_inputs_do_not_panic() {
    let bodies: &[(&str, Vec<u8>)] = &[
        ("application/json", Vec::new()),
        ("application/json", b"{truncated".to_vec()),
        ("application/json", b"[]".to_vec()),
        ("application/json", vec![0xFF, 0xFE, 0x00, 0x80]),
        ("application/x-www-form-urlencoded", b"a=%ZZ&b=&=c".to_vec()),
        ("application/octet-stream", vec![0xFF; 64]),
    ];
    let paths = [
        "/",
        "/api/v1/auth/guest",
        "/api/v1/worlds",
        "/api/v1/rooms?limit=999999",
        "/api/v1/lobbies/invalid%ZZ",
        "/%ZZ/../..",
    ];
    for method in ["GET", "POST", "PUT", "DELETE"] {
        for path in paths {
            for (ct, body) in bodies {
                let req = Request {
                    method: method.into(),
                    path: path.into(),
                    headers: vec![
                        ("Host".into(), "coherence.example.test".into()),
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

#[test]
fn adversarial_rs_wire_rejects_truncated_and_garbage() {
    assert_eq!(TendHeader::decode(&[]), None);
    for len in 1..7 {
        let mut buf = vec![0x80u8; len];
        buf[0] = 0x80; // reliable flag requires 7 bytes
        assert_eq!(TendHeader::decode(&buf), None, "len {len}");
    }
    let unreliable = TendHeader::decode(&[0x00]).expect("unreliable header");
    assert!(!unreliable.0.is_reliable);
    assert_eq!(unreliable.1, 1);

    assert_eq!(parse_connect_info(&[]), None);
    assert_eq!(parse_connect_info(&[0u8; 4]), None);
    assert_eq!(parse_connect_info(&[0u8; 12]), None);
    // Huge RLE string length in schema_id.
    let mut bad_rle = vec![0u8; 12];
    bad_rle.push(0xFF);
    assert_eq!(parse_connect_info(&bad_rle), None);
    // Huge u16 RLE length in auth_token.
    let mut bad_short = vec![0u8; 12];
    bad_short.push(0x00); // empty schema_id
    bad_short.extend_from_slice(&0xFFFFu16.to_le_bytes());
    assert_eq!(parse_connect_info(&bad_short), None);
}
