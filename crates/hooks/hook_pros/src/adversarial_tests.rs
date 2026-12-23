use crate::https::Request;
use crate::pros::pb::{
    MAX_GRPC_PAYLOAD, PbReader, ServiceIdentity, ServiceVersion, decode_title_id, grpc_unframe,
};

#[test]
fn adversarial_http_inputs_do_not_panic() {
    let bodies: &[(&str, Vec<u8>)] = &[
        ("application/json", Vec::new()),
        ("application/json", b"{truncated".to_vec()),
        ("application/grpc", vec![0x00, 0xFF, 0xFF, 0xFF, 0xFF]),
        ("application/grpc", vec![0x01, 0x00, 0x00, 0x00, 0x01, 0x00]),
        ("application/grpc", vec![0x00, 0x00, 0x00]),
        ("application/octet-stream", vec![0xFF; 64]),
    ];
    let paths = [
        "/",
        "/pros.auth.v1.AuthService/Authorize",
        "/hydra.v5.Authorization/GetEndpoint",
        "/api/v1/sessions?q=%ZZ",
        "/%ZZ/../..",
    ];
    for method in ["GET", "POST", "PUT", "DELETE"] {
        for path in paths {
            for (ct, body) in bodies {
                let req = Request {
                    method: method.into(),
                    path: path.into(),
                    headers: vec![
                        ("Host".into(), "pros.example.test".into()),
                        ("Content-Type".into(), (*ct).into()),
                    ],
                    body: body.clone(),
                };
                let resp = crate::handle(&req);
                assert!((100..600).contains(&resp.status));
            }
        }
    }
}

#[test]
fn adversarial_protobuf_and_grpc_unframe_reject_malformed() {
    // Oversized gRPC length > MAX_GRPC_PAYLOAD
    let over = (MAX_GRPC_PAYLOAD as u32 + 1).to_be_bytes();
    assert_eq!(grpc_unframe(&[0, over[0], over[1], over[2], over[3]]), None);
    // Unterminated varint (all high bits set)
    let mut r = PbReader::new(&[0x80; 12]);
    assert_eq!(r.read_varint(), None);
    // Truncated WIRE_I64 / WIRE_I32 / WIRE_LEN
    assert_eq!(PbReader::new(&[0x01, 0x02]).skip(1), None);
    assert_eq!(PbReader::new(&[0x01, 0x02]).skip(5), None);
    assert_eq!(PbReader::new(&[0x10, 0x01]).skip(2), None);
    // Invalid wire types (3, 4, 6, 7)
    for bad_wire in [3u32, 4, 6, 7] {
        assert_eq!(PbReader::new(&[]).skip(bad_wire), None);
    }
    // Field 0 tag rejected
    assert_eq!(PbReader::new(&[0x00]).next_tag(), None);
    // Decode functions handle garbage / truncated / invalid UTF-8 without panicking
    let garbage = [0xFFu8, 0xFF, 0x80, 0x1A, 0x03, 0xFF, 0xFE, 0xFD, 0x0A, 0x7F];
    let _ = ServiceVersion::decode(&garbage);
    let _ = ServiceIdentity::decode(&garbage);
    let _ = decode_title_id(&garbage);
    assert_eq!(decode_title_id(&[]), None);
}
