//! Shared HTTP conformance and adversarial-input probe suite for BaaS stand-in handlers.
//!
//! Ensures every HTTP `handle(&Request)` front end:
//! - never panics on malformed, truncated, deeply nested, oversized, or traversal inputs,
//! - always returns a valid HTTP status code (`100..=599`), and
//! - never reports store/DLC/entitlement/license probes as owned or granted.

use crate::host::{NoopHost, with_test_host};
use crate::util::http::{HttpResponse, Request};

const OVERSIZED_BODY_BYTES: usize = 256 * 1024;
const DEEP_JSON_DEPTH: usize = 256;

const ENTITLEMENT_GRANT_MARKERS: [&str; 5] = [
    "\"owned\":true",
    "\"entitled\":true",
    "\"granted\":true",
    "\"isowned\":true",
    "\"haslicense\":true",
];

fn make_request(host: &str, method: &str, path: &str, body: Vec<u8>) -> Request {
    Request {
        method: method.to_string(),
        path: path.to_string(),
        headers: vec![
            ("Host".to_string(), host.to_string()),
            ("Content-Type".to_string(), "application/json".to_string()),
        ],
        body,
    }
}

fn nested_json(depth: usize) -> Vec<u8> {
    let mut out = String::with_capacity(depth * 6 + 1);
    for _ in 0..depth {
        out.push_str("{\"a\":");
    }
    out.push('0');
    for _ in 0..depth {
        out.push('}');
    }
    out.into_bytes()
}

fn oversized_json(min_bytes: usize) -> Vec<u8> {
    let pad_len = min_bytes.saturating_sub(10);
    let mut out = String::with_capacity(pad_len + 16);
    out.push_str("{\"pad\":\"");
    for _ in 0..pad_len {
        out.push('x');
    }
    out.push_str("\"}");
    out.into_bytes()
}

fn normalize_body(body: &[u8]) -> String {
    String::from_utf8_lossy(body)
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

fn check_status(label: &str, resp: &HttpResponse) {
    assert!(
        (100..=599).contains(&resp.status),
        "conformance probe `{label}` returned invalid HTTP status {}",
        resp.status
    );
}

/// Runs the shared adversarial and entitlement-safety HTTP probe suite against `handle`.
pub fn assert_baas_http_conformance<R: Into<HttpResponse>>(
    host: &str,
    handle: impl Fn(&Request) -> R,
) {
    let _host = with_test_host(&NoopHost);

    let probes: Vec<(&str, Request)> = vec![
        (
            "malformed json on root",
            make_request(host, "POST", "/", b"{not valid json".to_vec()),
        ),
        (
            "malformed json on session",
            make_request(host, "POST", "/api/v1/session", b"{not valid json".to_vec()),
        ),
        (
            "truncated json",
            make_request(host, "POST", "/", b"{\"a\":{\"b\":[1,2".to_vec()),
        ),
        (
            "deeply nested json",
            make_request(host, "POST", "/", nested_json(DEEP_JSON_DEPTH)),
        ),
        (
            "path traversal with encoded nul",
            make_request(host, "GET", "/../../etc/passwd%00.json", Vec::new()),
        ),
        (
            "encoded path traversal",
            make_request(host, "GET", "/%2e%2e/%2e%2e/secret", Vec::new()),
        ),
        (
            "oversized json body",
            make_request(host, "POST", "/", oversized_json(OVERSIZED_BODY_BYTES)),
        ),
        (
            "unknown GET route",
            make_request(
                host,
                "GET",
                "/__peerparty_conformance_unknown_route__",
                Vec::new(),
            ),
        ),
        (
            "unknown POST route",
            make_request(
                host,
                "POST",
                "/__peerparty_conformance_unknown_route__",
                b"{}".to_vec(),
            ),
        ),
    ];

    for (label, req) in &probes {
        let resp = handle(req).into();
        check_status(label, &resp);
    }

    let entitlement_paths = [
        "/entitlements",
        "/store/purchases",
        "/catalog/dlc",
        "/licenses",
        "/inventory/entitlements",
    ];
    for method in ["GET", "POST"] {
        for path in entitlement_paths {
            let body = if method == "POST" {
                b"{}".to_vec()
            } else {
                Vec::new()
            };
            let req = make_request(host, method, path, body);
            let resp = handle(&req).into();
            let label = format!("{method} {path}");
            check_status(&label, &resp);
            let normalized = normalize_body(&resp.body);
            for marker in ENTITLEMENT_GRANT_MARKERS {
                assert!(
                    !normalized.contains(marker),
                    "entitlement probe `{label}` unexpectedly contained `{marker}`"
                );
            }
        }
    }
}

/// Sends a matrix of malformed, truncated, binary, and form-encoded bodies across
/// `GET`, `POST`, `PUT`, `DELETE`, and `PATCH` to each `path` and asserts every
/// call returns a valid HTTP status (`100..=599`) without panicking.
pub fn assert_handles_adversarial(
    host: &str,
    paths: &[&str],
    mut status_of: impl FnMut(&Request) -> u16,
) {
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
                let status = status_of(&req);
                assert!(
                    (100..600).contains(&status),
                    "unexpected status {status} for {method} {path} ({ct})",
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tuple_handler_passes_conformance() {
        assert_baas_http_conformance("example.test", |_req| (404u16, "{}".to_string()));
    }

    #[test]
    fn http_response_handler_passes_conformance() {
        assert_baas_http_conformance("example.test", |_req| {
            HttpResponse::json(404, "{\"items\":[]}")
        });
    }

    #[test]
    #[should_panic(expected = "\"owned\":true")]
    fn rejects_handler_granting_ownership_on_entitlements() {
        assert_baas_http_conformance("example.test", |req| {
            if req.path == "/entitlements" {
                HttpResponse::json(200, "{\"owned\": true}")
            } else {
                HttpResponse::json(404, "{}")
            }
        });
    }
}
