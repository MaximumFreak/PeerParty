use super::*;

const HOME: [u8; ADDRESS_LEN] = [
    192, 168, 1, 20, 0x8F, 0x23, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 82, 1, 2, 3, 0x8F, 0x23, 2,
];

fn described() -> Vec<Value> {
    vec![
        Value::Blob(HOME.to_vec()),
        Value::Blob(vec![0; 8]),
        Value::Blob(vec![0; 16]),
        Value::Number(7, 2),
        Value::Blob(b"co-op".to_vec()),
    ]
}

/// A player is never told the host's addresses, and gets the one it reaches it at.
#[test]
fn a_shared_match_hides_the_hosts_addresses() {
    let s = Session::read(&described()).unwrap();
    let text = s.encode();
    assert!(
        !text.contains("c0a80114") && !text.contains("52010203"),
        "{text}"
    );
    let there = Session::decode(&text).unwrap().at([198, 18, 7, 7]);
    let mut address = HOME;
    address[..4].copy_from_slice(&[198, 18, 7, 7]);
    address[18..22].copy_from_slice(&[198, 18, 7, 7]);
    assert_eq!(
        there.address, address,
        "the ports and the ones left out stay"
    );
    assert_eq!(there.rest, s.rest);
}

#[test]
fn a_match_lives_from_create_to_delete() {
    let given = create(&described()).unwrap();
    let mut described = described();
    described[1] = given[0].clone();
    assert_eq!(by_id(&given[..1])[0][2], given[1], "with the key given");
    described[3] = Value::Number(7, 1);
    assert!(update(&described));
    assert_eq!(by_id(&given[..1])[0][3], Value::Number(7, 1));
    assert_eq!(by_id(&given[..1])[0][2], given[1], "which an update leaves");
    assert!(find(&[]).is_empty(), "never this copy's own");
    delete(&given[..1]);
    assert!(by_id(&given[..1]).is_empty());
    assert!(!update(&described));
    assert_eq!(create(&described[..2]), None);
}

/// The numbers are those of a public match and of a private one, as a game sends them.
#[test]
fn a_search_finds_open_public_matches() {
    let of = |rest: [u64; 6]| {
        let mut all = described()[..3].to_vec();
        all.extend(rest.map(|v| Value::Number(7, v)));
        Session::read(&all).unwrap()
    };
    assert!(of([1, 1, 0, 0, 0, 1]).is_found());
    assert!(!of([1, 1, 0, 0, 2, 0]).is_found(), "a private one");
    assert!(!of([1, 1, 0, 0, 2, 0]).is_public(), "nor shared");
    assert!(of([0, 2, 0, 0, 0, 1]).is_public());
    assert!(!of([0, 2, 0, 0, 0, 1]).is_found(), "a full one");
}
