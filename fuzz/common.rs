use peerparty_hook_rt::host::https::server::Request;

pub fn http_request(input: &str, default_method: &str, host: &str) -> Request {
    let (method, rest) = input.split_once(' ').unwrap_or((default_method, input));
    let (path, body) = rest.split_once('\n').unwrap_or((rest, ""));
    Request {
        method: method.to_string(),
        path: path.to_string(),
        headers: vec![("Host".to_string(), host.to_string())],
        body: body.as_bytes().to_vec(),
    }
}
