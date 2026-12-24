use super::*;

impl World {
    /// This world with what `peer` published of its presence.
    pub fn with_published(mut self, peer: PeerId, text: &str) -> World {
        for p in &mut self.peers {
            if p.id == peer {
                p.published = Presence::decode(text);
            }
        }
        self
    }
}

/// Builds a minimal [`World`] fixture containing the local player and `peers`.
pub fn test_world(me: PeerId, name: &str, peers: &[(PeerId, &str)]) -> World {
    World {
        me,
        name: name.into(),
        peers: peers
            .iter()
            .map(|(id, n)| WorldPeer {
                id: *id,
                name: n.to_string(),
                published: None,
            })
            .collect(),
        lan: None,
    }
}

/// A request to the test host; `headers` are extra ones.
pub fn request(method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> Request {
    let mut h: Vec<(String, String)> = vec![("Host".into(), "api.example.test".into())];
    h.extend(headers.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    Request {
        method: method.into(),
        path: path.into(),
        headers: h,
        body: body.as_bytes().to_vec(),
    }
}

/// Runs one request through the router, with `st` as the copy's state.
pub fn call_with(
    world: &World,
    st: &mut State,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> Reply {
    let shared = Mutex::new(
        "rallyhere.test.state",
        std::mem::replace(st, State::new(None)),
    );
    let r = route(world, &shared, &request(method, path, headers, body));
    *st = shared.into_inner();
    r
}

/// Runs one request, with a bearer header when `auth` is given; (status, body).
pub fn call(
    world: &World,
    st: &mut State,
    method: &str,
    path: &str,
    auth: Option<&str>,
    body: &str,
) -> (u16, String) {
    let headers: Vec<(&str, &str)> = auth.map(|a| ("Authorization", a)).into_iter().collect();
    let r = call_with(world, st, method, path, &headers, body);
    (r.status, r.body)
}

/// Creates and returns a unique temporary directory tagged with `tag` for tests.
pub fn temp_dir(tag: &str) -> PathBuf {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("peerparty-rh-{tag}-{}-{n}", std::process::id()));
    #[expect(clippy::expect_used, reason = "test support helper")]
    std::fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}
