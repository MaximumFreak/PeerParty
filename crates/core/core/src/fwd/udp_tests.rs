use super::*;

fn reference_can_add(
    keys: &[(PeerId, u16, u16)],
    peer: PeerId,
    is_public: bool,
    max_per_peer: usize,
    max_public_total: usize,
    mut peer_is_public: impl FnMut(PeerId) -> bool,
) -> bool {
    if keys.iter().filter(|(p, _, _)| *p == peer).count() >= max_per_peer {
        return false;
    }
    if is_public {
        let total_pub = keys.iter().filter(|(p, _, _)| peer_is_public(*p)).count();
        if total_pub >= max_public_total {
            return false;
        }
    }
    true
}

#[test]
fn single_scan_matches_two_pass_reference() {
    let p1 = PeerId([1; 16]);
    let p2 = PeerId([2; 16]);
    let p3 = PeerId([3; 16]);
    let is_pub = |p: PeerId| p != p3;

    let empty: &[(PeerId, u16, u16)] = &[];
    assert!(can_add_udp_alias(
        empty.iter().copied(),
        p1,
        true,
        2,
        3,
        is_pub
    ));
    assert_eq!(
        can_add_udp_alias(empty.iter().copied(), p1, true, 2, 3, is_pub),
        reference_can_add(empty, p1, true, 2, 3, is_pub)
    );

    let keys = [
        (p1, 1000, 2000),
        (p2, 1001, 2001),
        (p3, 1002, 2002),
        (p2, 1003, 2003),
    ];

    for peer in [p1, p2, p3] {
        let is_public = is_pub(peer);
        for max_per_peer in [1, 2, 3] {
            for max_public_total in [1, 2, 3, 4] {
                let actual = can_add_udp_alias(
                    keys.iter().copied(),
                    peer,
                    is_public,
                    max_per_peer,
                    max_public_total,
                    is_pub,
                );
                let expected = reference_can_add(
                    &keys,
                    peer,
                    is_public,
                    max_per_peer,
                    max_public_total,
                    is_pub,
                );
                assert_eq!(actual, expected);
            }
        }
    }

    // Trusted peer never triggers the public-trust callback.
    let mut trust_calls = 0usize;
    let allowed = can_add_udp_alias(keys.iter().copied(), p3, false, 2, 1, |_| {
        trust_calls += 1;
        true
    });
    assert!(allowed);
    assert_eq!(trust_calls, 0);
}
