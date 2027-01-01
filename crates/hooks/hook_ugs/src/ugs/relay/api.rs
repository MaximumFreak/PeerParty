use super::*;

pub(crate) struct Running {
    pub(super) port: u16,
    server: Mutex<Server>,
}

type AnswerMap = Mutex<HashMap<u64, (peerparty_core::PeerId, Answer)>>;

pub(crate) struct RelayState {
    server: OnceLock<Option<&'static Running>>,
    answers: (AnswerMap, peerparty_core::sync::Condvar),
    allocs: Mutex<HashMap<String, Alloc>>,
}

impl RelayState {
    pub(crate) fn new() -> Self {
        Self {
            server: OnceLock::new(),
            answers: (
                Mutex::new("ugs.relay.answers", HashMap::new()),
                peerparty_core::sync::Condvar::new(),
            ),
            allocs: Mutex::new("ugs.relay.allocs", HashMap::new()),
        }
    }
}

/// This copy's relay (started on first use): its UDP port.
pub(super) fn relay() -> Option<&'static Running> {
    *super::super::state().relay.server.get_or_init(|| {
        let sock = match bind_socket() {
            Ok(s) => s,
            Err(e) => {
                log!("ugs relay could not open a UDP socket: {e}");
                return None;
            }
        };
        let port = match sock.local_addr() {
            Ok(a) if a.port() != 0 => a.port(),
            Ok(_) => {
                log!("ugs relay UDP socket bound to port 0");
                return None;
            }
            Err(e) => {
                log!("ugs relay could not read local UDP port: {e}");
                return None;
            }
        };
        // Do NOT register `port` with `peerparty_core::own::udp`: `Forwarder::for_peer`
        // refuses all tunneled traffic to `own` ports (`Refused::Own`), which would block
        // remote internet peers reaching this relay via the host's `198.18.0.0/15` stand-in.
        // Outbound sends from this socket already bypass `vlan`/`ipfwd` via `caller_is_peerparty()`.
        let running: &'static Running = Box::leak(Box::new(Running {
            port,
            server: Mutex::new("ugs.relay.server", Server::default()),
        }));
        let _ = sock.set_read_timeout(Some(Duration::from_millis(500)));
        std::thread::spawn(move || {
            let mut buf = vec![0u8; 65_535];
            loop {
                let (n, from) = match sock.recv_from(&mut buf) {
                    Ok(r) => r,
                    // Windows reports an ICMP "port unreachable" from a client that went
                    // away as an error on the next receive.
                    Err(e) => {
                        if !matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock
                                | std::io::ErrorKind::TimedOut
                                | std::io::ErrorKind::Interrupted
                        ) {
                            std::thread::sleep(Duration::from_millis(15));
                        }
                        continue;
                    }
                };
                let out = super::super::lock_sdk(&running.server, "ugs.relay.server").datagram(
                    from,
                    buf.get(..n).unwrap_or_default(),
                    Instant::now(),
                );
                for (to, pkt) in out {
                    let _ = sock.send_to(&pkt, to);
                }
            }
        });
        log!("ugs relay server on UDP port {port}");
        Some(running)
    })
}

/// Housekeeping from the event pump.
pub fn tick() {
    if let Some(Some(r)) = super::super::state().relay.server.get() {
        let gone = super::super::lock_sdk(&r.server, "ugs.relay.server").expire(Instant::now());
        for id in gone {
            let id_str = guid(&id);
            let Some(a) =
                super::super::lock_sdk(&super::super::state().relay.allocs, "ugs.relay.allocs")
                    .remove(&id_str)
            else {
                continue;
            };
            log!(
                "ugs relay: allocation {} expired{}",
                id_str,
                a.code
                    .as_deref()
                    .map(|c| format!(", join code {c} with it"))
                    .unwrap_or_default()
            );
            if let (Some(code), Some(lan)) = (a.code, net::lan()) {
                let _ = lan.destroy(&format!("relay:{code}"));
            }
        }
    }
}

// ---- allocations ----

struct Alloc {
    id: AllocId,
    data: Vec<u8>,
    code: Option<String>,
}

/// This copy's requests to codes' hosts for an allocation: None while waiting, then the
/// answer (None again inside: refused).
type Answer = Option<Option<(AllocId, Vec<u8>)>>;

type Reply = (u16, String);

fn random_array<const N: usize>() -> [u8; N] {
    let mut out = [0u8; N];
    let rand = random_bytes(N);
    for (dst, src) in out.iter_mut().zip(&rand) {
        *dst = *src;
    }
    out
}

fn meta(status: u16) -> Json {
    Json::obj(vec![
        ("requestId", Json::str(guid(&random_array::<16>()))),
        ("status", Json::Num(status as f64)),
    ])
}

fn err(status: u16, code: u32, title: &str, detail: &str) -> Reply {
    (status, error_body(status, code, title, detail))
}

fn endpoints(host: &str, port: u16) -> Json {
    Json::Arr(
        ["udp", "dtls"]
            .iter()
            .map(|t| {
                Json::obj(vec![
                    ("connectionType", Json::str(*t)),
                    ("network", Json::str("udp")),
                    ("reliable", Json::Bool(false)),
                    ("secure", Json::Bool(false)),
                    ("host", Json::str(host)),
                    ("port", Json::Num(port as f64)),
                ])
            })
            .collect(),
    )
}

pub(super) fn allocation(
    id: &AllocId,
    key: &[u8],
    data: &[u8],
    host: &str,
    port: u16,
    region: &str,
    host_data: Option<&[u8]>,
) -> Json {
    let mut a = vec![
        ("allocationId", Json::str(guid(id))),
        ("serverEndpoints", endpoints(host, port)),
        (
            "relayServer",
            Json::obj(vec![
                ("ipV4", Json::str(host)),
                ("port", Json::Num(port as f64)),
            ]),
        ),
        ("key", Json::str(base64(key))),
        ("connectionData", Json::str(base64(data))),
        ("allocationIdBytes", Json::str(base64(id))),
        ("region", Json::str(region)),
    ];
    if let Some(h) = host_data {
        a.push(("hostConnectionData", Json::str(base64(h))));
    }
    Json::obj(a)
}

fn parse_max_connections(v: &Json) -> Option<u16> {
    crate::ugs::parse_max_count(v).map(|n| n as u16)
}

fn allocate(body: &Json) -> Reply {
    let Some(max) = parse_max_connections(body.get("maxConnections")) else {
        return err(
            400,
            15001,
            "Invalid Request",
            "maxConnections must be an integer from 1 to 100",
        );
    };
    let Some(r) = relay() else {
        return err(
            503,
            15010,
            "No Suitable Relay",
            "PeerParty couldn't open its relay socket",
        );
    };
    let id: AllocId = random_array();
    let key = new_key();
    let data = connection_data(&id, true, max);
    if !super::super::lock_sdk(&r.server, "ugs.relay.server").add_host(
        id,
        max,
        key.clone(),
        Instant::now(),
    ) {
        return err(
            503,
            15010,
            "No Suitable Relay",
            "relay allocation limit reached",
        );
    }
    let region = body.get("region").as_str().unwrap_or("lan");
    let id_str = guid(&id);
    let alloc_json = allocation(&id, &key, &data, "127.0.0.1", r.port, region, None);
    super::super::lock_sdk(&super::super::state().relay.allocs, "ugs.relay.allocs").insert(
        id_str.clone(),
        Alloc {
            id,
            data,
            code: None,
        },
    );
    log!(
        "ugs relay: allocation {} for {max} connection(s), relay on port {}",
        id_str,
        r.port
    );
    let out = Json::obj(vec![
        ("meta", meta(201)),
        ("data", Json::obj(vec![("allocation", alloc_json)])),
    ]);
    (201, out.to_string())
}

fn join_code(body: &Json) -> Reply {
    let Some(lan) = net::lan() else {
        return err(503, 15010, "No Suitable Relay", "no LAN");
    };
    let key = body
        .get("allocationId")
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let existing = {
        let allocs =
            super::super::lock_sdk(&super::super::state().relay.allocs, "ugs.relay.allocs");
        let Some(a) = allocs.get(&key) else {
            return err(
                404,
                15008,
                "Allocation Not Found",
                "no such allocation on this copy",
            );
        };
        match &a.code {
            Some(c) => Ok(c.clone()),
            None => Err((a.id, a.data.clone())),
        }
    };
    let code = match existing {
        Ok(c) => c,
        Err((alloc_id, alloc_data)) => {
            let Some(r) = relay() else {
                return err(503, 15010, "No Suitable Relay", "no relay");
            };
            let code = random_text(6, CODE_ALPHABET);
            let lobby_id = format!("relay:{code}");
            let mut l = Lobby::new(NS);
            l.id = lobby_id.clone();
            l.bucket = code.clone();
            l.max_members = 1;
            l.host_migration = false;
            for (k, v) in [
                ("port", Value::Int(r.port as i64)),
                ("data", Value::Str(base64(&alloc_data))),
                ("alloc", Value::Str(guid(&alloc_id))),
            ] {
                l.attrs.push(Attr {
                    key: k.into(),
                    value: v,
                    public: true,
                });
            }
            if let Err(e) = lan.create_lobby(l) {
                return err(
                    500,
                    15000,
                    "Error",
                    &format!("couldn't publish the code: {e:?}"),
                );
            }
            let mut allocs =
                super::super::lock_sdk(&super::super::state().relay.allocs, "ugs.relay.allocs");
            match allocs.get_mut(&key) {
                None => {
                    drop(allocs);
                    let _ = lan.leave(&lobby_id);
                    return err(
                        404,
                        15008,
                        "Allocation Not Found",
                        "no such allocation on this copy",
                    );
                }
                Some(a) => {
                    if let Some(winner) = a.code.clone() {
                        drop(allocs);
                        let _ = lan.leave(&lobby_id);
                        winner
                    } else {
                        a.code = Some(code.clone());
                        drop(allocs);
                        log!("ugs relay: join code {code} for allocation {key}");
                        code
                    }
                }
            }
        }
    };
    let out = Json::obj(vec![
        ("meta", meta(200)),
        ("links", Json::obj(vec![])),
        ("data", Json::obj(vec![("joinCode", Json::str(code))])),
    ]);
    (200, out.to_string())
}

/// Resolves the relay endpoint IP for a join code.
///
/// PeerParty's UGS Relay UDP socket is PeerParty-owned, so it bypasses virtual LAN `bind()`
/// rewriting and binds `peerparty_core::bind_ip()` (`127.0.0.1` in loopback-only mode,
/// `0.0.0.0` otherwise) rather than the host slot's `127.100.0.x` backing IP. Returning a
/// `10.240.0.0/12` virtual LAN IP for a local split-screen host would cause `vlan` to rewrite
/// client datagrams to `127.100.0.x`, where the relay is not bound. Use `127.0.0.1` for local
/// split-screen hosts instead, and `lan.game_address(owner)` for remote peers.
pub(super) fn resolve_join_ip(
    is_me: bool,
    is_local_vlan_peer: bool,
    game_addr: Option<IpAddr>,
) -> Option<IpAddr> {
    if is_me {
        return Some(Ipv4Addr::LOCALHOST.into());
    }
    let addr = game_addr?;
    if is_local_vlan_peer {
        return Some(Ipv4Addr::LOCALHOST.into());
    }
    Some(addr)
}

fn join(body: &Json) -> Reply {
    let Some(lan) = net::lan() else {
        return err(503, 15010, "No Suitable Relay", "no LAN");
    };
    let code = body
        .get("joinCode")
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_ascii_uppercase();
    if code.is_empty() {
        return err(400, 15001, "Invalid Request", "a join code is needed");
    }
    // Our own code (a host joining itself, or two games in one process).
    let own = lan.lobby(&format!("relay:{code}"));
    let found = own.or_else(|| {
        let mut q = Query::new(NS);
        q.filters.push(Filter::Bucket {
            op: Op::Eq,
            value: code.clone(),
        });
        super::super::search(q, Duration::from_secs(2))
            .into_iter()
            .find(|l| l.namespace == NS)
    });
    let Some(l) = found else {
        log!("ugs relay: join code {code} isn't on the LAN");
        return err(
            404,
            15009,
            "Join Code Not Found",
            "no copy on the LAN has this join code",
        );
    };
    let is_me = l.owner == lan.me();
    let is_local_vlan_peer = !is_me
        && crate::net::vlan::active()
        && crate::net::vlan::vlan_ip_for_peer(l.owner).is_some();
    let game_addr = if is_me {
        None
    } else {
        lan.game_address(l.owner)
    };
    let Some(ip) = resolve_join_ip(is_me, is_local_vlan_peer, game_addr) else {
        return err(404, 15009, "Join Code Not Found", "the code's host left");
    };
    let attr = |k: &str| l.attr(k).map(|a| a.value.text()).unwrap_or_default();
    let port: u16 = attr("port").parse().unwrap_or(0);
    if port == 0 {
        return err(
            404,
            15009,
            "Join Code Not Found",
            "the code's relay port is unreadable",
        );
    }
    let Some(host_data) =
        crate::util::encoding::base64_decode(&attr("data")).filter(|d| d.len() == 255)
    else {
        return err(
            404,
            15009,
            "Join Code Not Found",
            "the code's host data is unreadable",
        );
    };
    // The allocation is the host's relay's to make: only it and this player learn the key.
    let made = if l.owner == lan.me() {
        make_client(&code)
    } else {
        ask_host(lan, l.owner, &code)
    };
    let Some((id, key)) = made else {
        log!("ugs relay: the host of code {code} gave no allocation");
        return err(
            404,
            15009,
            "Join Code Not Found",
            "the code's host didn't answer",
        );
    };
    let data = connection_data(&id, false, 0);
    log!(
        "ugs relay: joined code {code}: relay {ip}:{port}, allocation {} (made by the host's relay)",
        guid(&id)
    );
    let out = Json::obj(vec![
        ("meta", meta(200)),
        (
            "data",
            Json::obj(vec![(
                "allocation",
                allocation(
                    &id,
                    &key,
                    &data,
                    &ip.to_string(),
                    port,
                    "lan",
                    Some(&host_data),
                ),
            )]),
        ),
    ]);
    (200, out.to_string())
}

/// A joiner's allocation on this copy's relay, for one of this copy's join codes.
fn make_client(code: &str) -> Option<(AllocId, Vec<u8>)> {
    if !super::super::lock_sdk(&super::super::state().relay.allocs, "ugs.relay.allocs")
        .values()
        .any(|a| a.code.as_deref() == Some(code))
    {
        return None;
    }
    let r = relay()?;
    let id: AllocId = random_array();
    let key = new_key();
    super::super::lock_sdk(&r.server, "ugs.relay.server")
        .add_client(id, key.clone(), Instant::now())
        .then_some((id, key))
}

/// Asks the host of a join code for an allocation on its relay (the core's channel to
/// that player, which only the two of them read). None if it refuses or doesn't answer.
fn ask_host(
    lan: &peerparty_core::Lan,
    host: peerparty_core::PeerId,
    code: &str,
) -> Option<(AllocId, Vec<u8>)> {
    super::super::start_pump();
    let ask: u64 = u64::from_le_bytes(random_array());
    let mut m = ask.to_le_bytes().to_vec();
    m.extend_from_slice(code.as_bytes());
    let (lock, cv) = &super::super::state().relay.answers;
    crate::sys::lock(lock).insert(ask, (host, None));
    lan.send(host, SOCKET, CH_ASK, &m, peerparty_core::SendOpts::RELIABLE);
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut w = crate::sys::lock(lock);
    loop {
        if w.get(&ask).is_some_and(|(_, a)| a.is_some()) {
            return w.remove(&ask).and_then(|(_, a)| a).flatten();
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            w.remove(&ask);
            return None;
        }
        w = w.wait_timeout(cv, left);
    }
}

const PACKET_BATCH_LIMIT: usize = 256;

fn drain_batches<T>(
    batch: &mut Vec<T>,
    mut recv: impl FnMut(&mut Vec<T>) -> usize,
    mut on_batch: impl FnMut(&mut Vec<T>),
) {
    loop {
        batch.clear();
        if recv(batch) == 0 {
            break;
        }
        on_batch(batch);
    }
}

/// From the UGS pump: answers players asking this copy's relay for an allocation, and
/// takes the answers to this copy's own asking.
pub fn serve(lan: &peerparty_core::Lan) {
    let mut batch = Vec::new();
    drain_batches(
        &mut batch,
        |out| {
            lan.receive_batch_where_channel(
                PACKET_BATCH_LIMIT,
                |ch, s| ch == CH_ASK && s == SOCKET,
                out,
            )
        },
        |pkts| {
            for p in pkts.drain(..) {
                let Some((ask, code_bytes)) = p.data.split_at_checked(8) else {
                    continue;
                };
                let code = String::from_utf8_lossy(code_bytes);
                let mut reply = ask.to_vec();
                // Only someone this copy plays with: a LAN or room player, or a public one in a
                // lobby with us.
                if lan.knows(p.peer)
                    && let Some((id, key)) = make_client(&code)
                {
                    log!(
                        "ugs relay: allocation {} for {} on code {code}",
                        guid(&id),
                        p.peer
                    );
                    reply.extend_from_slice(&id);
                    reply.extend_from_slice(&key);
                }
                lan.send(
                    p.peer,
                    SOCKET,
                    CH_ANSWER,
                    &reply,
                    peerparty_core::SendOpts::RELIABLE,
                );
            }
        },
    );
    drain_batches(
        &mut batch,
        |out| {
            lan.receive_batch_where_channel(
                PACKET_BATCH_LIMIT,
                |ch, s| ch == CH_ANSWER && s == SOCKET,
                out,
            )
        },
        |pkts| {
            let (lock, cv) = &super::super::state().relay.answers;
            let mut answers = crate::sys::lock(lock);
            let mut woke = false;
            for p in pkts.drain(..) {
                let Some(ask) = p
                    .data
                    .get(..8)
                    .and_then(|b| b.try_into().ok())
                    .map(u64::from_le_bytes)
                else {
                    continue;
                };
                let made = if p.data.len() == 8 + 16 + 64 {
                    p.data
                        .get(8..24)
                        .and_then(|b| b.try_into().ok())
                        .map(|id| (id, p.data.get(24..).unwrap_or_default().to_vec()))
                } else {
                    None
                };
                // Only an answer someone here is waiting for.
                if let Some((expected_host, slot @ None)) = answers.get_mut(&ask)
                    && p.peer == *expected_host
                {
                    *slot = Some(made);
                    woke = true;
                }
            }
            if woke {
                cv.notify_all();
            }
        },
    );
}

fn regions() -> Reply {
    let out = Json::obj(vec![
        ("meta", meta(200)),
        (
            "data",
            Json::obj(vec![(
                "regions",
                Json::Arr(vec![Json::obj(vec![
                    ("id", Json::str("lan")),
                    ("description", Json::str("PeerParty LAN relay")),
                ])]),
            )]),
        ),
    ]);
    (200, out.to_string())
}

/// relay-allocations' routes.
pub fn handle(method: &str, path: &str, body: &Json) -> Reply {
    match (method, path.trim_end_matches('/')) {
        ("POST", "/v1/allocate") => allocate(body),
        ("POST", "/v1/joincode") => join_code(body),
        ("POST", "/v1/join") => join(body),
        ("GET", "/v1/regions") => regions(),
        _ => err(
            404,
            15404,
            "Not Found",
            "PeerParty doesn't answer this Relay call",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_max_connections_rejects_non_integers_and_non_finite() {
        assert_eq!(parse_max_connections(&Json::Num(8.0)), Some(8));
        assert_eq!(parse_max_connections(&Json::Num(1.0)), Some(1));
        assert_eq!(parse_max_connections(&Json::Num(100.0)), Some(100));
        assert_eq!(parse_max_connections(&Json::Num(0.0)), None);
        assert_eq!(parse_max_connections(&Json::Num(101.0)), None);
        assert_eq!(parse_max_connections(&Json::Num(2.75)), None);
        assert_eq!(parse_max_connections(&Json::Num(f64::NAN)), None);
        assert_eq!(parse_max_connections(&Json::Num(f64::INFINITY)), None);
    }

    #[test]
    fn drain_batches_invokes_callback_once_per_nonempty_batch() {
        let mut chunks = vec![vec![1u8, 2], vec![3u8]];
        let mut batch = Vec::new();
        let mut calls = 0usize;
        let mut seen = Vec::new();
        drain_batches(
            &mut batch,
            |out| {
                if chunks.is_empty() {
                    0
                } else {
                    let next = chunks.remove(0);
                    let len = next.len();
                    out.extend(next);
                    len
                }
            },
            |pkts| {
                calls += 1;
                seen.extend(pkts.drain(..));
            },
        );
        assert_eq!(calls, 2);
        assert_eq!(seen, vec![1, 2, 3]);
        assert!(batch.is_empty());

        drain_batches(&mut batch, |_| 0, |_| calls += 1);
        assert_eq!(calls, 2);
    }
}
