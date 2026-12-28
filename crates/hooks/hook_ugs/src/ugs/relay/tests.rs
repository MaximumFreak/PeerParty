use super::api::{allocation, relay, resolve_join_ip};
use super::*;

fn addr(p: u16) -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], p))
}

/// A test allocation's key.
fn key(id: &AllocId) -> Vec<u8> {
    (0..64u8).map(|i| i ^ id[0]).collect()
}

/// A Bind as Unity Transport writes it (RelayMessageBind.Write), signed with `key`.
fn bind_signed(id: &AllocId, host: bool, nonce: u16, key: &[u8]) -> Vec<u8> {
    let mut p = header(BIND).to_vec();
    p.push(0);
    p.extend_from_slice(&nonce.to_le_bytes());
    p.push(255);
    p.extend_from_slice(&connection_data(id, host, 2));
    let mac = bind_hmac(key, &p).unwrap();
    p.extend_from_slice(&mac);
    assert_eq!(p.len(), 295, "RelayMessageBind.Length");
    p
}

fn bind(id: &AllocId, host: bool) -> Vec<u8> {
    bind_signed(id, host, 0, &key(id))
}

/// A relay that made `host` (a host allocation) and `clients`.
fn server(host: AllocId, max: u16, clients: &[AllocId], now: Instant) -> Server {
    let mut s = Server::default();
    s.add_host(host, max, key(&host), now);
    for c in clients {
        assert!(s.add_client(*c, key(c), now));
    }
    s
}

fn ping(id: &AllocId) -> Vec<u8> {
    let mut p = header(PING).to_vec();
    p.extend_from_slice(id);
    p.extend_from_slice(&1u16.to_le_bytes());
    p
}

fn connect(client: &AllocId, host: &AllocId) -> Vec<u8> {
    let mut p = header(CONNECT_REQUEST).to_vec();
    p.extend_from_slice(client);
    p.push(255);
    p.extend_from_slice(&connection_data(host, true, 2));
    assert_eq!(p.len(), 276, "RelayMessageConnectRequest.k_Length");
    p
}

fn relay_msg(from: &AllocId, to: &AllocId, data: &[u8]) -> Vec<u8> {
    let mut p = header(RELAY).to_vec();
    p.extend_from_slice(from);
    p.extend_from_slice(to);
    p.extend_from_slice(&(data.len() as u16).to_be_bytes());
    p.extend_from_slice(data);
    p
}

#[test]
fn header_is_unity_transports() {
    // RelayMessageHeader: ushort 29402 (little-endian on the wire), version 0, type.
    assert_eq!(header(RELAY), [0xDA, 0x72, 0x00, 0x0A]);
    let id = [9u8; 16];
    let d = connection_data(&id, true, 7);
    assert_eq!(d.len(), 255);
    assert_eq!(parse_connection_data(&d), Some((id, true, 7)));
    assert_eq!(parse_connection_data(&[0u8; 255]), None);
    assert_eq!(guid(&[0xab; 16]).len(), 36);
}

#[test]
fn bind_connect_relay_and_disconnect() {
    let now = Instant::now();
    let (host, a, b, c) = ([1u8; 16], [2u8; 16], [3u8; 16], [4u8; 16]);
    let mut s = server(host, 2, &[a, b, c], now);
    // Bind: BindReceived back to the sender.
    for (id, port, is_host) in [(host, 1, true), (a, 2, false), (b, 3, false), (c, 4, false)] {
        let out = s.handle(addr(port), &bind(&id, is_host), now);
        assert_eq!(out, vec![(addr(port), header(BIND_RECEIVED).to_vec())]);
    }
    // Connect: Accepted from the host to the client.
    let out = s.handle(addr(2), &connect(&a, &host), now);
    assert_eq!(out, vec![(addr(2), pair(ACCEPTED, &host, &a))]);
    assert_eq!(out[0].1.len(), 36, "RelayMessageAccepted.k_Length");
    assert_eq!(
        s.handle(addr(3), &connect(&b, &host), now)[0].1[3],
        ACCEPTED
    );
    // A third client is over the host's limit of 2.
    assert_eq!(
        s.handle(addr(4), &connect(&c, &host), now)[0].1[3],
        REJECTED
    );
    // Asking again while connected is still accepted.
    assert_eq!(
        s.handle(addr(2), &connect(&a, &host), now)[0].1[3],
        ACCEPTED
    );
    // Relay both ways, verbatim.
    let up = relay_msg(&a, &host, b"hello");
    assert_eq!(s.handle(addr(2), &up, now), vec![(addr(1), up.clone())]);
    let down = relay_msg(&host, &a, &[0u8; 1200]);
    assert_eq!(s.handle(addr(1), &down, now), vec![(addr(2), down.clone())]);
    // A wrong length is dropped; an unbound sender is told to bind again.
    let mut bad = up.clone();
    bad.push(0);
    assert!(s.handle(addr(2), &bad, now).is_empty());
    let stranger = relay_msg(&[7u8; 16], &host, b"x");
    assert_eq!(
        s.handle(addr(9), &stranger, now)[0].1,
        error(&[7u8; 16], ERR_CLIENT_MISMATCH)
    );
    // Ping is echoed (the client counts any packet as life).
    let ping = ping(&a);
    assert_eq!(ping.len(), 22, "RelayMessagePing.k_Length");
    assert_eq!(s.handle(addr(2), &ping, now), vec![(addr(2), ping.clone())]);
    // Disconnect goes to the other side and frees a slot.
    let bye = pair(DISCONNECT, &a, &host);
    assert_eq!(s.handle(addr(2), &bye, now), vec![(addr(1), bye.clone())]);
    assert_eq!(
        s.handle(addr(4), &connect(&c, &host), now)[0].1[3],
        ACCEPTED
    );
    // Rebinding from a new port moves the allocation, once its old port has gone
    // quiet, or at once with a new Bind (the tests below are about the rest).
    let fresh = bind_signed(&c, false, 1, &key(&c));
    assert_eq!(s.handle(addr(40), &fresh, now)[0].1, header(BIND_RECEIVED));
    let later = now + REBIND_AFTER;
    assert_eq!(
        s.handle(addr(20), &bind(&b, false), later)[0].1,
        header(BIND_RECEIVED)
    );
    let down = relay_msg(&host, &b, b"to its new port");
    s.handle(addr(1), &bind(&host, true), later);
    assert_eq!(s.handle(addr(1), &down, later), vec![(addr(20), down)]);
}

/// Allocation ids aren't secret (they are in every packet, and in lobby data), and
/// nothing in a packet proves who sent it but where it came from. Each of these took
/// over a connected player's traffic, or aimed the relay at an address of choice.
#[test]
fn an_allocation_stays_with_the_address_that_bound_it() {
    let now = Instant::now();
    let (host, a, x) = ([1u8; 16], [2u8; 16], [9u8; 16]);
    let mut s = server(host, 4, &[a, x], now);
    s.handle(addr(1), &bind(&host, true), now);
    s.handle(addr(2), &bind(&a, false), now);
    assert_eq!(
        s.handle(addr(2), &connect(&a, &host), now)[0].1[3],
        ACCEPTED
    );
    let (thief, soon) = (addr(66), now + Duration::from_secs(1));
    // A ping, a connect request, a packet and a disconnect, each naming the
    // joiner's allocation from somewhere else; then a Bind for it.
    for forged in [
        ping(&a),
        connect(&a, &host),
        relay_msg(&a, &host, b"x"),
        pair(DISCONNECT, &a, &host),
    ] {
        let out = s.handle(thief, &forged, soon);
        assert!(
            out.iter()
                .all(|(to, p)| *to == thief && p.get(3) != Some(&RELAY)),
            "{out:?}"
        );
    }
    // A Bind copied off the network (the same nonce) moves nothing; one the thief
    // makes without the key, or with another allocation's, isn't even answered.
    assert!(s.handle(thief, &bind(&a, false), soon).is_empty());
    assert!(
        s.handle(thief, &bind_signed(&a, false, 7, &[0u8; 64]), soon)
            .is_empty()
    );
    assert!(
        s.handle(thief, &bind_signed(&a, false, 7, &key(&x)), soon)
            .is_empty()
    );
    let mut flipped = bind_signed(&a, false, 7, &key(&a));
    flipped[20] ^= 1;
    assert!(s.handle(thief, &flipped, soon).is_empty());
    // The joiner's traffic still goes to the joiner, and the joiner is still connected.
    let down = relay_msg(&host, &a, b"for the joiner");
    assert_eq!(s.handle(addr(1), &down, soon), vec![(addr(2), down)]);
    assert_eq!(s.clients_of(&host), 1);

    // An allocation bound from an address of the sender's choosing isn't somewhere
    // packets can be sent: only a joiner and its host pass them.
    s.handle(addr(77), &bind(&x, false), soon);
    let aimed = relay_msg(&a, &x, &[0u8; 1000]);
    assert_eq!(
        s.handle(addr(2), &aimed, soon),
        vec![(addr(2), error(&a, ERR_NOT_CONNECTED))]
    );

    // Allocations the relay didn't make can't be bound at all, and what it keeps
    // has an end.
    for i in 0..(MAX_BOUND as u32 + 50) {
        let mut id = [0xEEu8; 16];
        id[..4].copy_from_slice(&i.to_le_bytes());
        assert!(
            s.handle(addr(1000 + (i % 60_000) as u16), &bind(&id, false), soon)
                .is_empty()
        );
        s.add_client(id, key(&id), soon);
    }
    assert_eq!(s.keys.len(), MAX_BOUND);
    assert!(s.bound.len() <= MAX_BOUND);
}

/// Unity Transport's HMAC (RelayServerData.ComputeBindHMAC) for a known key, nonce
/// and connection data, worked by hand from its definition: HMAC-SHA256 over
/// DA 72 00 00 | 00 | nonce (little-endian) | FF | 255 bytes of connection data.
#[test]
fn the_bind_hmac_is_unity_transports() {
    let key: Vec<u8> = (0..64).collect();
    let data = connection_data(&[0x42; 16], false, 0);
    let mut m = vec![0xDA, 0x72, 0x00, 0x00, 0x00, 0x34, 0x12, 0xFF];
    m.extend_from_slice(&data);
    let want = crate::util::crypto::hmac_sha256(&key, &m);
    let mut pkt = header(BIND).to_vec();
    pkt.push(1); // accept mode: not part of the HMAC
    pkt.extend_from_slice(&0x1234u16.to_le_bytes());
    pkt.push(255);
    pkt.extend_from_slice(&data);
    assert_eq!(bind_hmac(&key, &pkt), Some(want));
    assert_eq!(bind_hmac(&key, &pkt[..100]), None);
}

#[test]
fn joiners_allocations_are_made_by_the_hosts_relay_and_never_bound_ones_expire() {
    let now = Instant::now();
    let (host, a) = ([1u8; 16], [2u8; 16]);
    let mut s = server(host, 4, &[a], now);
    // The host is bound and still talking (an unbound one would go too).
    s.handle(addr(1), &bind(&host, true), now);
    s.handle(addr(1), &ping(&host), now + UNBOUND_KEY_LIFE);
    s.expire(now + UNBOUND_KEY_LIFE + Duration::from_secs(1));
    assert!(s.keys.contains_key(&host) && !s.keys.contains_key(&a));
    assert!(s.handle(addr(2), &bind(&a, false), now).is_empty());
    // A bound joiner keeps its key while it talks; once it has gone quiet it's gone.
    assert!(s.add_client(a, key(&a), now));
    assert_eq!(
        s.handle(addr(2), &bind(&a, false), now)[0].1,
        header(BIND_RECEIVED)
    );
    s.expire(now + IDLE - Duration::from_secs(1));
    assert!(s.keys.contains_key(&a));
    s.expire(now + IDLE + Duration::from_secs(1));
    assert!(!s.keys.contains_key(&a) && s.keys.contains_key(&host));
}

/// A DTLS client's handshake with the relay, done in place.
fn dtls_bind(
    s: &mut Server,
    port: u16,
    id: &AllocId,
    host: bool,
    now: Instant,
) -> dtls::client::Client {
    let mut c = dtls::client::Client::new(id, &key(id), true);
    let out = s.datagram(addr(port), &c.hello(), now);
    assert!(
        !s.tls.contains_key(&addr(port)),
        "no session before the cookie"
    );
    let (again, _) = c.recv(&out[0].1);
    let out = s.datagram(addr(port), &again.unwrap(), now);
    let (f3, _) = c.recv(&out[0].1);
    let out = s.datagram(addr(port), &f3.unwrap(), now);
    c.recv(&out[0].1);
    assert!(c.open);
    let out = s.datagram(addr(port), &c.seal(&bind(id, host)), now);
    assert_eq!(out.len(), 1);
    assert_eq!(c.recv(&out[0].1).1, vec![header(BIND_RECEIVED).to_vec()]);
    c
}

#[test]
fn dtls_and_plain_clients_share_a_host() {
    let now = Instant::now();
    let (host, a, b) = ([1u8; 16], [2u8; 16], [3u8; 16]);
    let mut s = server(host, 4, &[a, b], now);
    let mut h = dtls_bind(&mut s, 1, &host, true, now);
    let mut ca = dtls_bind(&mut s, 2, &a, false, now);
    s.datagram(addr(3), &bind(&b, false), now);
    assert_eq!(
        s.datagram(addr(3), &connect(&b, &host), now)[0].1[3],
        ACCEPTED
    );
    // The DTLS joiner connects and talks to the DTLS host, sealed both ways.
    let out = s.datagram(addr(2), &ca.seal(&connect(&a, &host)), now);
    assert_eq!(ca.recv(&out[0].1).1, vec![pair(ACCEPTED, &host, &a)]);
    let up = relay_msg(&a, &host, b"hello");
    let out = s.datagram(addr(2), &ca.seal(&up), now);
    assert_eq!(out[0].0, addr(1));
    assert_eq!(h.recv(&out[0].1).1, vec![up]);
    // The plain joiner reaches the DTLS host too, and hears back in the clear.
    let up = relay_msg(&b, &host, b"plain");
    let out = s.datagram(addr(3), &up, now);
    assert_eq!(h.recv(&out[0].1).1, vec![up]);
    let down = relay_msg(&host, &b, b"back");
    let out = s.datagram(addr(1), &h.seal(&down), now);
    assert_eq!(out, vec![(addr(3), down)]);
    // A wrong key ends the session without a word in the clear.
    let mut bad = dtls::client::Client::new(&[9u8; 16], &[0u8; 64], true);
    let out = s.datagram(addr(9), &bad.hello(), now);
    let (again, _) = bad.recv(&out[0].1);
    let out = s.datagram(addr(9), &again.unwrap(), now);
    let (f3, _) = bad.recv(&out[0].1);
    s.datagram(addr(9), &f3.unwrap(), now);
    assert!(!s.tls.contains_key(&addr(9)));
    s.expire(now + IDLE + Duration::from_secs(1));
    assert!(s.tls.is_empty());
}

#[test]
fn spoofed_client_hello_cannot_teardown_or_downgrade_dtls_session() {
    let now = Instant::now();
    let (host, a) = ([1u8; 16], [2u8; 16]);
    let mut s = server(host, 4, &[a], now);
    let mut h = dtls_bind(&mut s, 1, &host, true, now);
    let mut ca = dtls_bind(&mut s, 2, &a, false, now);
    let out = s.datagram(addr(2), &ca.seal(&connect(&a, &host)), now);
    assert_eq!(ca.recv(&out[0].1).1, vec![pair(ACCEPTED, &host, &a)]);

    // Unauthenticated epoch-0 ClientHello from a's address gets only a
    // HelloVerifyRequest; the live DTLS session stays open and sealed.
    let mut spoof = dtls::client::Client::new(&a, &key(&a), true);
    let out = s.datagram(addr(2), &spoof.hello(), now);
    assert_eq!(out.len(), 1);
    assert!(s.tls.get(&addr(2)).is_some_and(|sess| sess.is_open()));

    // Malformed epoch-0 ClientHello from a's address is silently ignored.
    let m = dtls::handshake_msg(1, 0, &[0xFE, 0xFD, 1, 2, 3]);
    let mut malformed = vec![22, 0xFE, 0xFD, 0, 0, 0, 0, 0, 0, 0, 9];
    malformed.extend_from_slice(&(m.len() as u16).to_be_bytes());
    malformed.extend_from_slice(&m);
    assert!(s.datagram(addr(2), &malformed, now).is_empty());
    assert!(s.tls.get(&addr(2)).is_some_and(|sess| sess.is_open()));

    // Sealed host-to-client traffic still works after both spoofs.
    let down = relay_msg(&host, &a, b"still sealed");
    let out = s.datagram(addr(1), &h.seal(&down), now);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].0, addr(2));
    assert!(dtls::is_dtls(&out[0].1));
    assert_eq!(ca.recv(&out[0].1).1, vec![down]);

    // Legitimate reconnect from the same address (echoing the cookie) succeeds, and
    // clears prior allocation bindings until the client re-binds and re-connects.
    let mut ca2 = dtls::client::Client::new(&a, &key(&a), true);
    let out = s.datagram(addr(2), &ca2.hello(), now);
    let (again, _) = ca2.recv(&out[0].1);
    let out = s.datagram(addr(2), &again.unwrap(), now);
    let (f3, _) = ca2.recv(&out[0].1);
    let out = s.datagram(addr(2), &f3.unwrap(), now);
    ca2.recv(&out[0].1);
    assert!(ca2.open);
    assert!(!s.bound.contains_key(&a));
    assert!(!s.links.contains_key(&a));
    let out = s.datagram(addr(2), &ca2.seal(&bind(&a, false)), now);
    assert_eq!(ca2.recv(&out[0].1).1, vec![header(BIND_RECEIVED).to_vec()]);
    let out = s.datagram(addr(2), &ca2.seal(&connect(&a, &host)), now);
    assert_eq!(ca2.recv(&out[0].1).1, vec![pair(ACCEPTED, &host, &a)]);
    let down2 = relay_msg(&host, &a, b"after reconnect");
    let out = s.datagram(addr(1), &h.seal(&down2), now);
    assert_eq!(ca2.recv(&out[0].1).1, vec![down2]);

    // Closing the DTLS session unbinds the client so host-to-client traffic never
    // falls back to plaintext.
    let _ = s.datagram(addr(2), &ca2.close_notify(), now);
    assert!(!s.tls.contains_key(&addr(2)));
    let after_close = relay_msg(&host, &a, b"never plaintext");
    let out = s.datagram(addr(1), &h.seal(&after_close), now);
    assert!(
        out.iter().all(|(to, _)| *to != addr(2)),
        "must not send plaintext to closed DTLS peer"
    );
    assert_eq!(h.recv(&out[0].1).1, vec![error(&host, ERR_NOT_CONNECTED)]);
}

#[test]
fn dtls_reconnect_clears_prior_allocation_binding() {
    let now = Instant::now();
    let (host, a, b) = ([1u8; 16], [2u8; 16], [3u8; 16]);
    let mut s = server(host, 4, &[a, b], now);
    let mut h = dtls_bind(&mut s, 1, &host, true, now);
    let mut ca = dtls_bind(&mut s, 2, &a, false, now);
    let out = s.datagram(addr(2), &ca.seal(&connect(&a, &host)), now);
    assert_eq!(ca.recv(&out[0].1).1, vec![pair(ACCEPTED, &host, &a)]);
    assert!(s.bound.contains_key(&a));
    assert_eq!(s.links.get(&a), Some(&host));

    // Reconnect from the same address using a different allocation's PSK.
    let mut cb = dtls::client::Client::new(&b, &key(&b), true);
    let out = s.datagram(addr(2), &cb.hello(), now);
    let (again, _) = cb.recv(&out[0].1);
    let out = s.datagram(addr(2), &again.unwrap(), now);
    assert!(
        !s.bound.contains_key(&a),
        "prior binding must be cleared on DTLS reconnect"
    );
    assert!(
        !s.links.contains_key(&a),
        "prior link must be cleared on DTLS reconnect"
    );
    let (f3, _) = cb.recv(&out[0].1);
    let out = s.datagram(addr(2), &f3.unwrap(), now);
    cb.recv(&out[0].1);
    assert!(cb.open);

    // Host traffic for the old allocation must not be sealed under the new session.
    let stale = relay_msg(&host, &a, b"stale alloc");
    let out = s.datagram(addr(1), &h.seal(&stale), now);
    assert!(out.iter().all(|(to, _)| *to != addr(2)));
    assert_eq!(h.recv(&out[0].1).1, vec![error(&host, ERR_NOT_CONNECTED)]);
}

#[test]
fn unknown_hosts_and_self_connects_are_errors() {
    let now = Instant::now();
    let mut s = Server::default();
    let (host, a) = ([1u8; 16], [2u8; 16]);
    s.add_client(a, key(&a), now);
    s.handle(addr(2), &bind(&a, false), now);
    assert_eq!(
        s.handle(addr(2), &connect(&a, &host), now)[0].1,
        error(&a, ERR_NOT_FOUND)
    );
    s.add_host(a, 4, key(&a), now);
    let mut p = header(CONNECT_REQUEST).to_vec();
    p.extend_from_slice(&a);
    p.push(255);
    p.extend_from_slice(&connection_data(&a, true, 4));
    assert_eq!(s.handle(addr(2), &p, now)[0].1, error(&a, ERR_SELF_CONNECT));
    // Garbage and foreign headers are ignored.
    assert!(s.handle(addr(2), b"\x00\x01", now).is_empty());
    assert!(
        s.handle(addr(2), &[0x13, 0x37, 0, 0, 1, 2, 3], now)
            .is_empty()
    );
}

#[test]
fn idle_allocations_expire() {
    let t0 = Instant::now();
    let mut s = server([1; 16], 1, &[[2; 16]], t0);
    s.handle(addr(1), &bind(&[1; 16], true), t0);
    s.handle(addr(2), &bind(&[2; 16], false), t0);
    s.handle(addr(2), &connect(&[2; 16], &[1; 16]), t0);
    s.expire(t0 + IDLE + Duration::from_secs(1));
    assert_eq!(s.clients_of(&[1; 16]), 0);
    let r = relay_msg(&[2; 16], &[1; 16], b"x");
    assert_eq!(s.handle(addr(2), &r, t0)[0].1[3], ERROR);
}

#[test]
fn a_host_allocation_lasts_while_bound_and_goes_once_quiet() {
    let t0 = Instant::now();
    let mut s = server([1; 16], 1, &[], t0);
    s.handle(addr(1), &bind(&[1; 16], true), t0);
    // Still talking long after it was made: kept.
    let later = t0 + UNBOUND_KEY_LIFE + Duration::from_secs(5);
    s.handle(addr(1), &ping(&[1; 16]), later);
    assert!(s.expire(later).is_empty());
    assert!(s.hosts.contains_key(&[1; 16]));
    // Quiet past IDLE: unbound, and past its life, so gone with its key.
    assert_eq!(
        s.expire(later + IDLE + Duration::from_secs(1)),
        vec![[1; 16]]
    );
    assert!(!s.hosts.contains_key(&[1; 16]) && !s.keys.contains_key(&[1; 16]));
    // Never bound: gone once its life is up, not before.
    let mut s = server([3; 16], 1, &[], t0);
    assert!(
        s.expire(t0 + UNBOUND_KEY_LIFE - Duration::from_secs(1))
            .is_empty()
    );
    assert_eq!(s.expire(t0 + UNBOUND_KEY_LIFE), vec![[3; 16]]);
}

#[test]
fn allocations_parse_as_the_sdk_models_expect() {
    let id = [5u8; 16];
    let k = new_key();
    let a = allocation(
        &id,
        &k,
        &connection_data(&id, false, 0),
        "10.0.0.2",
        4000,
        "lan",
        Some(&connection_data(&[6; 16], true, 2)),
    );
    assert_eq!(
        crate::util::encoding::base64_decode(a.get("allocationIdBytes").as_str().unwrap()).unwrap(),
        id.to_vec()
    );
    assert_eq!(
        crate::util::encoding::base64_decode(a.get("key").as_str().unwrap()).unwrap(),
        k,
        "RelayHMACKey, 64 bytes"
    );
    assert_eq!(k.len(), 64);
    assert_ne!(k, new_key(), "random per allocation");
    assert_eq!(
        crate::util::encoding::base64_decode(a.get("connectionData").as_str().unwrap())
            .unwrap()
            .len(),
        255
    );
    let eps = a.get("serverEndpoints").as_arr();
    assert!(
        eps.iter()
            .any(|e| e.get("connectionType").as_str() == Some("dtls")
                && e.get("secure") == &Json::Bool(false))
    );
    assert_eq!(handle("GET", "/v1/regions", &Json::Null).0, 200);
    assert_eq!(
        handle(
            "POST",
            "/v1/allocate",
            &Json::obj(vec![("maxConnections", Json::Num(0.0))])
        )
        .0,
        400
    );
}

#[test]
fn join_ip_uses_loopback_for_local_hosts_and_game_addr_for_remote_peers() {
    let lan_ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 30));
    let stand_in = IpAddr::V4(Ipv4Addr::new(198, 18, 0, 5));

    assert_eq!(
        resolve_join_ip(true, false, None),
        Some(IpAddr::V4(Ipv4Addr::LOCALHOST))
    );
    assert_eq!(
        resolve_join_ip(true, true, Some(lan_ip)),
        Some(IpAddr::V4(Ipv4Addr::LOCALHOST))
    );
    assert_eq!(
        resolve_join_ip(false, true, Some(lan_ip)),
        Some(IpAddr::V4(Ipv4Addr::LOCALHOST))
    );
    assert_eq!(
        resolve_join_ip(false, true, Some(IpAddr::V4(Ipv4Addr::LOCALHOST))),
        Some(IpAddr::V4(Ipv4Addr::LOCALHOST))
    );
    assert_eq!(resolve_join_ip(false, true, None), None);
    assert_eq!(resolve_join_ip(false, false, Some(lan_ip)), Some(lan_ip));
    assert_eq!(
        resolve_join_ip(false, false, Some(stand_in)),
        Some(stand_in)
    );
    assert_eq!(resolve_join_ip(false, false, None), None);
}

#[test]
fn relay_port_is_not_held_as_own_for_internet_forwarding() {
    let r = relay().expect("ugs relay server should bind");
    assert!(
        !peerparty_core::own::is_held(false, r.port),
        "UGS Relay UDP port must stay reachable by Forwarder for remote internet peers"
    );
}

#[test]
fn expire_gate_tracks_all_four_maps_exact_boundary_and_partial_sweeps() {
    let t0 = Instant::now();

    // 1. Empty relay fast-path.
    let mut s = Server::default();
    assert_eq!(s.next_expire, None);
    assert!(s.expire(t0 + Duration::from_secs(999)).is_empty());
    assert_eq!(s.next_expire, None);

    // 2. Host + client keys arm UNBOUND_KEY_LIFE.
    let h1 = [1u8; 16];
    let c1 = [2u8; 16];
    s.add_host(h1, 2, key(&h1), t0);
    assert_eq!(s.next_expire, Some(t0 + UNBOUND_KEY_LIFE));
    assert!(s.add_client(c1, key(&c1), t0 + Duration::from_secs(10)));
    assert_eq!(s.next_expire, Some(t0 + UNBOUND_KEY_LIFE));

    // Before deadline: fast-path skips sweep and keeps both entries.
    assert!(
        s.expire(t0 + UNBOUND_KEY_LIFE - Duration::from_millis(1))
            .is_empty()
    );
    assert!(s.hosts.contains_key(&h1));
    assert!(s.keys.contains_key(&c1));

    // 3. BIND tightens next_expire to IDLE, PING refreshes last_seen.
    let t_bind = t0 + Duration::from_secs(20);
    let _ = s.handle(addr(1001), &bind(&c1, false), t_bind);
    assert_eq!(s.next_expire, Some(t_bind + IDLE));
    let t_ping = t_bind + Duration::from_secs(50);
    let _ = s.handle(addr(1001), &ping(&c1), t_ping);
    // Earlier deadline remains until sweep recomputes the true minimum.
    assert_eq!(s.next_expire, Some(t_bind + IDLE));
    assert!(s.expire(t_bind + IDLE).is_empty());
    assert!(s.bound.contains_key(&c1));
    assert_eq!(s.next_expire, Some(t_ping + IDLE));

    // 4. DTLS session entry inserted in `tls` expires cleanly at its exact deadline.
    let t_tls = t_ping + Duration::from_secs(10);
    let tls_addr = addr(2002);
    s.tls.insert(tls_addr, dtls::Session::new(t_tls));
    s.note_expire(t_tls + IDLE);
    assert_eq!(s.next_expire, Some(t_ping + IDLE));

    // Partial sweep at exact boundary `t_ping + IDLE`: drops `c1` bound+key, keeps `tls` & `h1`.
    assert!(s.expire(t_ping + IDLE).is_empty());
    assert!(!s.bound.contains_key(&c1));
    assert!(!s.keys.contains_key(&c1));
    assert!(s.tls.contains_key(&tls_addr));
    assert!(s.hosts.contains_key(&h1));
    assert_eq!(s.next_expire, Some(t_tls + IDLE));

    // Partial sweep at exact boundary `t_tls + IDLE`: drops `tls`, keeps `h1`.
    assert!(s.expire(t_tls + IDLE).is_empty());
    assert!(!s.tls.contains_key(&tls_addr));
    assert!(s.hosts.contains_key(&h1));
    assert_eq!(s.next_expire, Some(t0 + UNBOUND_KEY_LIFE));

    // Final sweep at exact boundary `t0 + UNBOUND_KEY_LIFE`: drops `h1`, resets next_expire to None.
    assert_eq!(s.expire(t0 + UNBOUND_KEY_LIFE), vec![h1]);
    assert!(s.hosts.is_empty());
    assert!(s.keys.is_empty());
    assert!(s.bound.is_empty());
    assert!(s.tls.is_empty());
    assert_eq!(s.next_expire, None);
}

#[test]
fn expire_gate_arms_on_dtls_datagram_touch_and_drops_unbound_client_key() {
    let t0 = Instant::now();
    let mut s = Server::default();
    let c = [9u8; 16];
    assert!(s.add_client(c, key(&c), t0));
    assert_eq!(s.next_expire, Some(t0 + UNBOUND_KEY_LIFE));
    assert!(
        s.expire(t0 + UNBOUND_KEY_LIFE - Duration::from_secs(1))
            .is_empty()
    );
    assert!(s.keys.contains_key(&c));
    assert!(s.expire(t0 + UNBOUND_KEY_LIFE).is_empty());
    assert!(!s.keys.contains_key(&c));
    assert_eq!(s.next_expire, None);

    // A fresh Server receiving a non-closing DTLS session update arms IDLE via note_expire.
    let mut s2 = Server::default();
    let t1 = t0 + Duration::from_secs(5);
    let from = addr(3003);
    s2.tls.insert(from, dtls::Session::new(t1));
    let _ = s2.datagram(from, &[22, 0xfe, 0xfd, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0], t1);
    assert_eq!(s2.next_expire, Some(t1 + IDLE));
    assert!(s2.expire(t1 + IDLE - Duration::from_millis(1)).is_empty());
    assert!(s2.tls.contains_key(&from));
    assert!(s2.expire(t1 + IDLE).is_empty());
    assert!(!s2.tls.contains_key(&from));
    assert_eq!(s2.next_expire, None);
}
